package org.r86;

import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;

/** The r86 library (android/native/r86_jni.c over apple/r86/Bridge/r86.h). */
final class Native {
    static {
        System.loadLibrary("r86");
    }

    private Native() {}

    // Commands for command().
    static final int PAUSE = 0, RESUME = 1, RESET = 2, POWER_BUTTON = 3, CTRL_ALT_DEL = 4,
            RELEASE_INPUT = 5, POWER_ON = 6;
    // status() states.
    static final int RUNNING = 0, PAUSED = 1, OFF = 2, FAILED = 3, MANAGED_OFF = 4;

    // Library: JSON text; mutators return null or an error message.
    static String libraryList(String root) { return str(nLibraryList(b(root))); }
    static String presets() { return str(nPresets()); }
    static String memoryChoices() { return str(nMemoryChoices()); }
    static String detectIso(String path) { return str(nDetectIso(b(path))); }
    static String detectDisk(String path) { return str(nDetectDisk(b(path))); }
    static String suggestName(String root, String base) { return str(nSuggestName(b(root), b(base))); }

    static String create(String root, String name, String os, int memoryMiB, long diskMiB,
            String iso) {
        return str(nCreate(b(root), b(name), b(os), memoryMiB, diskMiB, b(iso)));
    }

    /** Blocks for seconds: call it off the main thread. */
    static String createDos(String root, String name, String os, int memoryMiB, long diskMiB,
            String iso, String share, String setup) {
        return str(nCreateDos(b(root), b(name), b(os), memoryMiB, diskMiB, b(iso), b(share),
                b(setup)));
    }

    static String createExisting(String root, String name, String os, int memoryMiB,
            String disk) {
        return str(nCreateExisting(b(root), b(name), b(os), memoryMiB, b(disk)));
    }

    static String set(String directory, String key, String value) {
        return str(nSet(b(directory), b(key), b(value)));
    }

    static String delete(String directory) { return str(nDelete(b(directory))); }

    /** Starts a machine; throws with the library's message. */
    static long start(String directory, String firmware, String logs, int width, int height) {
        byte[][] error = new byte[1][];
        long vm = nStart(b(directory), b(firmware), b(logs), width, height, error);
        if (vm == 0) {
            String message = str(error[0]);
            throw new IllegalStateException(message != null ? message : "Cannot start");
        }
        return vm;
    }

    /** Null ejects. */
    static void changeCd(long vm, String path) { nChangeCd(vm, b(path)); }
    static String remoteUrl(long vm) { return str(nRemoteUrl(vm)); }
    static String log(long vm) { return str(nLog(vm)); }
    static String takeMessage(long vm) { return str(nTakeMessage(vm)); }

    static native void free(long vm);
    static native void command(long vm, int command);
    /** USB HID keyboard page usage. */
    static native void hidKey(long vm, int usage, boolean down);
    /** Relative PS/2 motion; buttons 1 left, 2 right, 4 middle. */
    static native void mouse(long vm, int dx, int dy, int buttons);
    /** Absolute 0..65535 per axis while pointerActive; wheel > 0 scrolls down. */
    static native void pointer(long vm, int x, int y, int buttons, int wheel);
    static native boolean pointerActive(long vm);
    static native void setVolume(long vm, int percent);
    static native void setRemote(long vm, boolean on);
    /** out = {state, instructions per second}. */
    static native void status(long vm, long[] out);
    /** Copies a frame newer than have into direct RGBA pixels; out = {width, height, serial}. */
    static native boolean frame(long vm, long have, ByteBuffer pixels, long[] out);
    /** Interleaved stereo 48 kHz samples; returns frames read. */
    static native int audioRead(long vm, short[] samples, int frames);

    private static byte[] b(String s) { return s == null ? null : s.getBytes(StandardCharsets.UTF_8); }
    private static String str(byte[] b) { return b == null ? null : new String(b, StandardCharsets.UTF_8); }

    private static native byte[] nLibraryList(byte[] root);
    private static native byte[] nPresets();
    private static native byte[] nMemoryChoices();
    private static native byte[] nDetectIso(byte[] path);
    private static native byte[] nDetectDisk(byte[] path);
    private static native byte[] nSuggestName(byte[] root, byte[] base);
    private static native byte[] nCreate(byte[] root, byte[] name, byte[] os, int memoryMiB,
            long diskMiB, byte[] iso);
    private static native byte[] nCreateDos(byte[] root, byte[] name, byte[] os, int memoryMiB,
            long diskMiB, byte[] iso, byte[] share, byte[] setup);
    private static native byte[] nCreateExisting(byte[] root, byte[] name, byte[] os,
            int memoryMiB, byte[] disk);
    private static native byte[] nSet(byte[] directory, byte[] key, byte[] value);
    private static native byte[] nDelete(byte[] directory);
    private static native long nStart(byte[] directory, byte[] firmware, byte[] logs, int width,
            int height, byte[][] error);
    private static native void nChangeCd(long vm, byte[] path);
    private static native byte[] nRemoteUrl(long vm);
    private static native byte[] nLog(long vm);
    private static native byte[] nTakeMessage(long vm);
}
