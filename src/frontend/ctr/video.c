#include <citro3d.h>
#include <stdlib.h>
#include <string.h>

// PICA textures have power-of-two dimensions. Tiles also cover VGA modes
// wider than the hardware's 1024-texel limit without changing sample points.
enum { TILE = 256 };
typedef struct { int x, y, w, h; } Rect;
typedef struct {
    int w, h, columns, count;
    C3D_Tex *tiles;
} Image;

extern u32 _binary_ctr_video_shbin_start[], _binary_ctr_video_shbin_end[];
static DVLB_s *shader;
static shaderProgram_s program;
static bool active, program_ready;
static C3D_RenderTarget *screen;
static int columns;
static Image guest, ui;

static void release_image(Image *image) {
    for (int i = 0; i < image->count; ++i) C3D_TexDelete(&image->tiles[i]);
    free(image->tiles);
    *image = (Image){0};
}

static int texture_size(int pixels) {
    int size = 8;
    while (size < pixels && size < TILE) size *= 2;
    return size;
}

static bool create_image(Image *image, int w, int h) {
    release_image(image);
    image->columns = (w + TILE - 1) / TILE;
    int rows = (h + TILE - 1) / TILE;
    image->tiles = calloc(image->columns * rows, sizeof(*image->tiles));
    if (!image->tiles) return false;
    for (int y = 0; y < h; y += TILE) {
        for (int x = 0; x < w; x += TILE) {
            C3D_Tex *tex = &image->tiles[image->count];
            if (!C3D_TexInit(tex, texture_size(w-x), texture_size(h-y), GPU_RGB565)) {
                release_image(image);
                return false;
            }
            image->count++;
            C3D_TexSetFilter(tex, GPU_NEAREST, GPU_NEAREST);
            C3D_TexSetWrap(tex, GPU_CLAMP_TO_EDGE, GPU_CLAMP_TO_EDGE);
        }
    }
    image->w = w;
    image->h = h;
    return true;
}

// Each 8x8 texture tile interleaves the low three x and y bits.
static const u8 morton[8] = {0, 1, 4, 5, 16, 17, 20, 21};

// Swizzle the intersecting pixels. Flush each rectangle's range of Morton
// tiles once per texture. Clean bytes between tile rows stay in place.
static void upload_rect(Image *image, const void *pixels, bool rgba, Rect r) {
    for (int by = r.y / TILE * TILE; by < r.y + r.h; by += TILE) {
        int y0 = r.y > by ? r.y - by : 0;
        int y1 = r.y + r.h - by < TILE ? r.y + r.h - by : TILE;
        for (int bx = r.x / TILE * TILE; bx < r.x + r.w; bx += TILE) {
            int x0 = r.x > bx ? r.x - bx : 0;
            int x1 = r.x + r.w - bx < TILE ? r.x + r.w - bx : TILE;
            C3D_Tex *tex = &image->tiles[(by / TILE) * image->columns + bx / TILE];
            u16 *data = tex->data;
            for (int y = y0; y < y1; ++y) {
                int source = (by + y) * image->w + bx;
                u16 *block = data + (y & ~7) * tex->width + 2 * morton[y & 7];
                for (int x = x0; x < x1; ++x) {
                    u16 color;
                    if (rgba) {
                        const u8 *p = (const u8 *)pixels + 4 * (source + x);
                        color = ((p[0] & 0xf8u) << 8) | ((p[1] & 0xfcu) << 3) | (p[2] >> 3);
                    } else {
                        color = ((const u16 *)pixels)[source + x];
                    }
                    block[(x & ~7) * 8 + morton[x & 7]] = color;
                }
            }
            u16 *first = data + (y0 & ~7) * tex->width + (x0 & ~7) * 8;
            u16 *end = data + ((y1 - 1) & ~7) * tex->width + ((x1 + 7) & ~7) * 8;
            GSPGPU_FlushDataCache(first, (end - first) * sizeof(*data));
        }
    }
}

static bool upload(Image *image, int w, int h, const void *pixels, bool rgba,
                   const Rect *regions, unsigned count) {
    Rect all = {0, 0, w, h};
    if (image->w != w || image->h != h) {
        if (!create_image(image, w, h)) return false;
        regions = &all;
        count = 1;
    }
    for (unsigned i = 0; i < count; ++i) {
        if (regions[i].w > 0 && regions[i].h > 0) upload_rect(image, pixels, rgba, regions[i]);
    }
    return true;
}

static float round_pica_float(float value) {
    // Immediate attributes lose seven mantissa bits in libctru. Round before
    // that truncation so a fractional viewport does not bias texel selection.
    u32 bits;
    memcpy(&bits, &value, sizeof(bits));
    bits = (bits + 0x3f + ((bits >> 7) & 1)) & ~0x7fu;
    memcpy(&value, &bits, sizeof(value));
    return value;
}

static void vertex(float x, float y, float u, float v) {
    // The LCD target is rotated 90 degrees. PICA's clip-space depth is [-1,0].
    C3D_ImmSendAttrib(round_pica_float(1.0f - y * (2.0f / 240.0f)),
                      round_pica_float(1.0f - x * (2.0f / columns)), -0.5f, 1.0f);
    C3D_ImmSendAttrib(round_pica_float(u), round_pica_float(v), 0.0f, 1.0f);
}

// The first LCD sample whose centre selects a texel in the next tile.
static int lcd_edge(int source_delta, int source_size, int lcd_size) {
    return (2 * source_delta * lcd_size + source_size - 1) / (2 * source_size);
}

static float tex_coord(int edge, int src, int src_size, int dst_size, int tile, int texture_size) {
    int numerator = edge * src_size + (src - tile) * dst_size;
    // At an even integer reduction every sample lies exactly between texels.
    // Choose the second one at its centre, consistently on both triangles.
    float bias = src_size % (2 * dst_size) == 0 ? 0.5f : 0.0f;
    return ((float)numerator / dst_size + bias) / texture_size;
}

static void draw(const Image *image, Rect src, Rect dst) {
    if (src.w <= 0 || src.h <= 0 || dst.w <= 0 || dst.h <= 0) return;
    for (int by = src.y / TILE * TILE; by < src.y + src.h; by += TILE) {
        int y0 = src.y > by ? src.y : by;
        int y1 = src.y + src.h < by + TILE ? src.y + src.h : by + TILE;
        int top = lcd_edge(y0 - src.y, src.h, dst.h);
        int bottom = lcd_edge(y1 - src.y, src.h, dst.h);
        if (top == bottom) continue;
        for (int bx = src.x / TILE * TILE; bx < src.x + src.w; bx += TILE) {
            int x0 = src.x > bx ? src.x : bx;
            int x1 = src.x + src.w < bx + TILE ? src.x + src.w : bx + TILE;
            int left = lcd_edge(x0 - src.x, src.w, dst.w);
            int right = lcd_edge(x1 - src.x, src.w, dst.w);
            if (left == right) continue;
            C3D_Tex *tex = &image->tiles[(by / TILE) * image->columns + bx / TILE];
            // Keep the same screen-to-source mapping on both sides of a seam.
            float u0 = tex_coord(left, src.x, src.w, dst.w, bx, tex->width);
            float u1 = tex_coord(right, src.x, src.w, dst.w, bx, tex->width);
            // PICA's v=1 edge corresponds to the first uploaded row.
            float v0 = 1.0f - tex_coord(top, src.y, src.h, dst.h, by, tex->height);
            float v1 = 1.0f - tex_coord(bottom, src.y, src.h, dst.h, by, tex->height);
            C3D_TexBind(0, tex);
            C3D_ImmDrawBegin(GPU_TRIANGLE_STRIP);
            vertex(dst.x + left,  dst.y + top,    u0, v0);
            vertex(dst.x + right, dst.y + top,    u1, v0);
            vertex(dst.x + left,  dst.y + bottom, u0, v1);
            vertex(dst.x + right, dst.y + bottom, u1, v1);
            C3D_ImmDrawEnd();
        }
    }
}

bool r86_video_init(void) {
    if (!C3D_Init(C3D_DEFAULT_CMDBUF_SIZE)) return false;
    active = true;
    columns = gfxIsWide() ? 800 : 400;
    screen = C3D_RenderTargetCreate(240, columns, GPU_RB_RGB565, -1);
    if (!screen || !create_image(&ui, columns, 240)) return false;
    C3D_RenderTargetSetOutput(screen, GFX_TOP, GFX_LEFT,
        GX_TRANSFER_IN_FORMAT(GX_TRANSFER_FMT_RGB565) | GX_TRANSFER_OUT_FORMAT(GX_TRANSFER_FMT_RGB565));
    shader = DVLB_ParseFile(_binary_ctr_video_shbin_start,
        (uintptr_t)_binary_ctr_video_shbin_end - (uintptr_t)_binary_ctr_video_shbin_start);
    if (!shader || R_FAILED(shaderProgramInit(&program))) return false;
    program_ready = true;
    if (R_FAILED(shaderProgramSetVsh(&program, &shader->DVLE[0]))) return false;
    C3D_BindProgram(&program);
    C3D_AttrInfo *attrs = C3D_GetAttrInfo();
    AttrInfo_Init(attrs);
    AttrInfo_AddLoader(attrs, 0, GPU_FLOAT, 4);
    AttrInfo_AddLoader(attrs, 1, GPU_FLOAT, 2);
    C3D_DepthTest(false, GPU_ALWAYS, GPU_WRITE_COLOR);
    C3D_CullFace(GPU_CULL_NONE);
    C3D_TexEnv *env = C3D_GetTexEnv(0);
    C3D_TexEnvInit(env);
    C3D_TexEnvSrc(env, C3D_Both, GPU_TEXTURE0, GPU_TEXTURE0, GPU_TEXTURE0);
    C3D_TexEnvFunc(env, C3D_Both, GPU_REPLACE);
    return true;
}

void r86_video_release_guest(void) {
    if (guest.tiles && C3D_FrameBegin(0)) {
        C3D_TexBind(0, NULL);
        release_image(&guest);
        C3D_FrameEnd(GX_CMDLIST_FLUSH);
    }
}

void r86_video_exit(void) {
    if (!active) return;
    if (screen) C3D_RenderTargetDelete(screen);
    release_image(&guest);
    release_image(&ui);
    if (program_ready) shaderProgramFree(&program);
    if (shader) DVLB_Free(shader);
    C3D_Fini();
}

static void start_drawing(void) {
    C3D_RenderTargetClear(screen, C3D_CLEAR_COLOR, 0, 0);
    C3D_FrameDrawOn(screen);
}

bool r86_3ds_present(const u16 *pixels, size_t count) {
    if (count != (size_t)columns*240 || !C3D_FrameBegin(0)) return false;
    Rect all = {0, 0, columns, 240};
    bool ok = upload(&ui, columns, 240, pixels, false, &all, 1);
    if (ok) {
        start_drawing();
        draw(&ui, all, all);
    }
    C3D_FrameEnd(GX_CMDLIST_FLUSH);
    return ok;
}

bool r86_3ds_guest_regions(const u8 *rgba, int w, int h, const Rect *regions, unsigned region_count,
                           Rect src, Rect dst, const u16 *canvas, const Rect *overlays,
                           unsigned count) {
    if (!C3D_FrameBegin(0)) return false;
    bool ok = upload(&guest, w, h, rgba, true, regions, region_count) &&
              upload(&ui, columns, 240, canvas, false, overlays, count);
    if (ok) {
        start_drawing();
        draw(&guest, src, dst);
        for (unsigned i = 0; i < count; ++i) {
            Rect r = overlays[i];
            draw(&ui, r, r);
        }
    }
    // The GPU reads retained textures with the CPU's writes already flushed.
    C3D_FrameEnd(GX_CMDLIST_FLUSH);
    return ok;
}
