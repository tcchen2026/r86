#include <3ds.h>
#include <malloc.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/statvfs.h>
#include <unistd.h>

// newlib owns the stack, emulator, JIT code and metadata. libctru assigns the
// remaining process commit to the separately addressed linear heap for guest RAM.
u32 __ctru_heap_size;
extern u32 __ctru_linear_heap_size;
static u32 launch_jit_mib = 4;

void __real___system_allocateHeaps(void);

void __wrap___system_allocateHeaps(void) {
    Handle resource;
    ResourceLimitType commit = RESLIMIT_COMMIT;
    s64 grant;
    if (R_SUCCEEDED(svcGetResourceLimit(&resource, CUR_PROCESS_HANDLE))) {
        if (R_SUCCEEDED(svcGetResourceLimitLimitValues(&grant, resource, &commit, 1))) {
            // Of the application modes, only the New 3DS 178 MiB grant exceeds 124 MiB.
            if (grant > (124LL << 20)) {
                launch_jit_mib = 16;
                __ctru_linear_heap_size = 136 << 20; // 128 MiB guest plus display/audio
            } else if (grant >= (64LL << 20)) {
                __ctru_heap_size = 32 << 20;
            }
        }
        svcCloseHandle(resource);
    }
    __real___system_allocateHeaps();
}

u32 r86_3ds_jit_cache_mib(void) { return launch_jit_mib; }

u32 __stacksize__ = 2 << 20;
static void *sockets;
static void shutdown_console(void);
void r86_3ds_stop_display(void);
static atomic_uint top_vblanks;

static void top_vblank(void *unused) {
    (void)unused;
    atomic_fetch_add_explicit(&top_vblanks, 1, memory_order_relaxed);
}

u32 r86_3ds_vblanks(void) {
    return atomic_load_explicit(&top_vblanks, memory_order_relaxed);
}

bool r86_3ds_is_new(void) {
    bool is_new = false;
    return R_SUCCEEDED(APT_CheckNew3DS(&is_new)) && is_new;
}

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
    gspSetEventCallback(GSPGPU_EVENT_VBlank0, top_vblank, NULL, false);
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
    r86_3ds_stop_display();
    if (sockets) { socExit(); free(sockets); sockets = NULL; }
    romfsExit();
    gspSetEventCallback(GSPGPU_EVENT_VBlank0, NULL, NULL, false);
    gfxExit();
}

// libctru's text console normally flushes both LCDs after a newline. It
// owns only the bottom LCD here. The top writer flushes its own back buffer.
void __wrap_gfxFlushBuffers(void) {
    u16 w, h;
    void *fb = gfxGetFramebuffer(GFX_BOTTOM, GFX_LEFT, &w, &h);
    GSPGPU_FlushDataCache(fb, (size_t)w * h * gspGetBytesPerPixel(gfxGetScreenFormat(GFX_BOTTOM)));
}

static Thread display_thread;
static LightEvent frame_ready, display_active;
static LightLock lcd_access;
static aptHookCookie display_hook;
static unsigned paused;
static atomic_bool stopping;

static void display_lifecycle(APT_HookType hook, void *unused) {
    (void)unused;
    LightLock_Lock(&lcd_access);
    switch (hook) {
        case APTHOOK_ONSUSPEND: paused |= 1; break;
        case APTHOOK_ONRESTORE: paused &= ~1u; break;
        case APTHOOK_ONSLEEP:   paused |= 2; break;
        case APTHOOK_ONWAKEUP:  paused &= ~2u; break;
        default: break;
    }
    if (paused) LightEvent_Clear(&display_active);
    else LightEvent_Signal(&display_active);
    LightLock_Unlock(&lcd_access);
}

bool r86_3ds_start_display(ThreadFunc entry, void *data) {
    LightEvent_Init(&frame_ready, RESET_ONESHOT);
    LightEvent_Init(&display_active, RESET_STICKY);
    LightEvent_Signal(&display_active);
    paused = 0;
    atomic_store(&stopping, false);
    display_thread = threadCreate(entry, data, 64 * 1024, 0x30, 2, false);
    if (!display_thread) return false;
    aptHook(&display_hook, display_lifecycle, NULL);
    return true;
}

void r86_3ds_wake_display(void) {
    LightEvent_Signal(&frame_ready);
}

bool r86_3ds_wait_frame(void) {
    LightEvent_Wait(&frame_ready);
    return !atomic_load(&stopping);
}

void r86_3ds_stop_display(void) {
    if (!display_thread) return;
    aptUnhook(&display_hook);
    atomic_store(&stopping, true);
    LightEvent_Signal(&display_active);
    LightEvent_Signal(&frame_ready);
    if (R_FAILED(threadJoin(display_thread, U64_MAX))) abort();
    threadFree(display_thread);
    display_thread = NULL;
}

// libctru returns the back buffer in portrait order. Each band writes a
// whole 32-byte cache line per column before moving to the next column.
static bool write_top(const u16 *pixels, size_t count) {
    while (gspIsPresentPending(GFX_TOP)) gspWaitForVBlank();
    u16 rows, columns;
    u16 *fb = (u16 *)gfxGetFramebuffer(GFX_TOP, GFX_LEFT, &rows, &columns);
    if (!fb || rows != 240 || count != (size_t)columns * rows) return false;
    for (unsigned y = 0; y < rows; y += 16) {
        for (unsigned x = 0; x < columns; x++) {
            u16 *dst = fb + x * rows + (rows - y - 16);
            const u16 *src = pixels + y * columns + x;
            for (unsigned i = 0; i < 16; i++)
                dst[15-i] = src[i * columns];
        }
    }
    if (R_FAILED(GSPGPU_FlushDataCache(fb, count * sizeof(*fb)))) return false;
    gfxScreenSwapBuffers(GFX_TOP, false);
    return true;
}

bool r86_3ds_present(const u16 *pixels, size_t count) {
    if (!display_thread) return write_top(pixels, count);
    // Finish an in-flight write before APT gives GSP to HOME or the keyboard.
    for (;;) {
        LightEvent_Wait(&display_active);
        LightLock_Lock(&lcd_access);
        if (atomic_load(&stopping)) {
            LightLock_Unlock(&lcd_access);
            return true;
        }
        if (!paused) break;
        LightLock_Unlock(&lcd_access);
    }
    bool ok = write_top(pixels, count);
    LightLock_Unlock(&lcd_access);
    return ok;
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
