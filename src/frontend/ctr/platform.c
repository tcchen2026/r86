#include <3ds.h>
#include <malloc.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/statvfs.h>
#include <unistd.h>

// newlib owns the stack, emulator, JIT code and metadata. libctru assigns the
// remaining process commit to the separately addressed linear heap for guest RAM.
#ifndef R86_APP_HEAP_MIB
#define R86_APP_HEAP_MIB 32
#endif
u32 __ctru_heap_size = R86_APP_HEAP_MIB << 20;
u32 __stacksize__ = 2 << 20;
static void *sockets;
static void shutdown_console(void);

int r86_3ds_init(void) {
    gfxInit(GSP_RGB565_OES, GSP_RGB565_OES, false);
    if (R_SUCCEEDED(cfguInit())) {
        u8 model;
        if (R_SUCCEEDED(CFGU_GetSystemModel(&model)) && model != CFG_MODEL_2DS)
            gfxSetWide(true);
        cfguExit();
    }
    consoleInit(GFX_BOTTOM, NULL);
    osSetSpeedupEnable(true);
    if (atexit(shutdown_console)) return -1;
    int rc = romfsInit();
    if (rc) return rc;
    chdir("sdmc:/");
    sockets = memalign(4096, 1 << 20);
    if (sockets && R_FAILED(socInit(sockets, 1 << 20))) {
        free(sockets);
        sockets = NULL;
    }
    printf("r86  %ux240\n\n", gfxIsWide() ? 800u : 400u);
    puts("D-pad       Navigate\nA / B       Enter / Back\nX / Y       Tab / Space\nR / L       Mouse clicks\nCircle Pad  Move pointer\nTouchscreen Trackpad\nSELECT      Guest keyboard\nSTART       VM menu");
    if (!sockets) puts("\nWi-Fi sockets unavailable");
    return 0;
}

void r86_3ds_error(const char *text) {
    printf("%s\nPress START to exit.\n", text);
    while (aptMainLoop()) {
        gspWaitForVBlank();
        hidScanInput();
        if (hidKeysDown() & KEY_START) break;
    }
}

static void shutdown_console(void) {
    if (sockets) { socExit(); free(sockets); sockets = NULL; }
    romfsExit();
    gfxExit();
}

bool r86_3ds_present_rows(const u16 *pixels, size_t count, size_t first, size_t end) {
    // libctru reports the rotated framebuffer dimensions in portrait order.
    static u16 *recent, *older;
    static size_t last_first, last_end;
    static u16 last_columns;
    u16 rows, columns;
    u16 *fb = (u16 *)gfxGetFramebuffer(GFX_TOP, GFX_LEFT, &rows, &columns);
    if (!fb || rows != 240 || count != (size_t)columns * rows || first > end || end > rows)
        return false;
    if (first == end) return true;
    size_t from = first, to = end;
    if (columns != last_columns) recent = older = NULL;
    if (fb != recent && fb != older) {
        from = 0;
        to = rows;
    } else if (fb != recent) {
        // This back buffer also needs the changes sent on the previous swap.
        if (last_first < from) from = last_first;
        if (last_end > to) to = last_end;
    }
    older = recent;
    recent = fb;
    last_columns = columns;
    last_first = first;
    last_end = end;
    // Write one 32-byte cache line per column from a band of 16 source rows.
    for (unsigned y = from & ~15u; y < to; y += 16) {
        for (unsigned x = 0; x < columns; x++) {
            u16 *dst = fb + x * rows + (rows - y - 16);
            const u16 *src = pixels + y * columns + x;
            for (unsigned i = 0; i < 16; i++)
                dst[15 - i] = src[i * columns];
        }
    }
    GSPGPU_FlushDataCache(fb, count * sizeof(*fb));
    gfxScreenSwapBuffers(GFX_TOP, false);
    return true;
}

bool r86_3ds_present(const u16 *pixels, size_t count) {
    return r86_3ds_present_rows(pixels, count, 0, 240);
}

struct Input { u32 held; s16 dx, dy; };
int r86_3ds_poll(struct Input *input) {
    static u64 next;
    static bool touching;
    static touchPosition last;
    u64 now = svcGetSystemTick();
    if (now < next) return 0;
    next = now + SYSCLOCK_ARM11 / 60;
    if (!aptMainLoop()) return -1;
    hidScanInput();
    input->held = hidKeysHeld();
    circlePosition pad;
    hidCircleRead(&pad);
    input->dx = pad.dx / 20;
    input->dy = -pad.dy / 20;
    if (input->held & KEY_TOUCH) {
        touchPosition pos;
        hidTouchRead(&pos);
        if (touching) {
            input->dx += (int)pos.px - last.px;
            input->dy += (int)pos.py - last.py;
        }
        last = pos;
    }
    touching = (input->held & KEY_TOUCH) != 0;
    return 1;
}

bool r86_3ds_keyboard(char *text, size_t capacity, const char *initial) {
    SwkbdState keyboard;
    swkbdInit(&keyboard, SWKBD_TYPE_NORMAL, 2, (capacity - 1) / 4);
    swkbdSetInitialText(&keyboard, initial);
    return swkbdInputText(&keyboard, text, capacity) == SWKBD_BUTTON_CONFIRM;
}

int r86_3ds_free_space(const char *dir, u64 *bytes) {
    struct statvfs st;
    if (statvfs(dir, &st) < 0) return -1;
    *bytes = (u64)st.f_bavail * st.f_frsize;
    return 0;
}

enum { AUDIO_BUFFERS = 3, AUDIO_FRAMES = 512 };
static ndspWaveBuf waves[AUDIO_BUFFERS];
static s16 *audio;
static size_t queued, wave;

int r86_3ds_audio_open(void) {
    int rc = ndspInit();
    if (rc) return rc;
    audio = linearAlloc(AUDIO_BUFFERS * AUDIO_FRAMES * 2 * sizeof(*audio));
    if (!audio) { ndspExit(); return -1; }
    memset(waves, 0, sizeof(waves));
    for (unsigned i = 0; i < AUDIO_BUFFERS; ++i) {
        waves[i].data_pcm16 = audio + i * AUDIO_FRAMES * 2;
        waves[i].nsamples = AUDIO_FRAMES;
    }
    ndspSetOutputMode(NDSP_OUTPUT_STEREO);
    ndspChnReset(0);
    ndspChnSetRate(0, 48000.0f);
    ndspChnSetFormat(0, NDSP_FORMAT_STEREO_PCM16);
    queued = wave = 0;
    return 0;
}

void r86_3ds_audio_write(const s16 *samples, size_t frames) {
    while (frames) {
        ndspWaveBuf *w = &waves[wave];
        if (w->status == NDSP_WBUF_QUEUED || w->status == NDSP_WBUF_PLAYING) return;
        size_t n = AUDIO_FRAMES - queued;
        if (n > frames) n = frames;
        memcpy(audio + (wave * AUDIO_FRAMES + queued) * 2, samples, n * 2 * sizeof(*samples));
        samples += 2*n; frames -= n; queued += n;
        if (queued == AUDIO_FRAMES) {
            DSP_FlushDataCache(w->data_vaddr, AUDIO_FRAMES * 2 * sizeof(*samples));
            ndspChnWaveBufAdd(0, w);
            wave = (wave + 1) % AUDIO_BUFFERS;
            queued = 0;
        }
    }
}

void r86_3ds_audio_close(void) {
    ndspChnWaveBufClear(0);
    ndspExit();
    linearFree(audio);
    audio = NULL;
}
