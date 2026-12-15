package org.r86;

import android.graphics.Bitmap;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTrack;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;

/**
 * One running machine. The library runs it on its own core thread; this
 * object copies new frames into a bitmap on the UI thread and plays sound
 * from an audio thread. free() turns the machine off and flushes its disks.
 */
final class Session {
    final String directory;
    private long vm;
    private final long[] frameInfo = new long[3];
    private final long[] statusInfo = new long[2];
    private ByteBuffer pixels = ByteBuffer.allocateDirect(640 * 480 * 4).order(ByteOrder.nativeOrder());
    private Bitmap bitmap;
    private long serial;
    private Thread audio;
    private volatile boolean playing;

    Session(String directory, long vm) {
        this.directory = directory;
        this.vm = vm;
        playing = true;
        audio = new Thread(this::playAudio, "r86-audio");
        audio.start();
    }

    boolean alive() { return vm != 0; }

    /** The newest guest image, or null before the first frame. */
    Bitmap bitmap() { return bitmap; }

    /** Copies a newer frame; true if the bitmap changed. */
    boolean poll() {
        if (vm == 0) return false;
        boolean copied = Native.frame(vm, serial, pixels, frameInfo);
        int width = (int) frameInfo[0], height = (int) frameInfo[1];
        long needed = (long) width * height * 4;
        if (!copied && frameInfo[2] != serial && needed > pixels.capacity()) {
            pixels = ByteBuffer.allocateDirect((int) needed).order(ByteOrder.nativeOrder());
            copied = Native.frame(vm, serial, pixels, frameInfo);
        }
        if (!copied || width <= 0 || height <= 0) return false;
        serial = frameInfo[2];
        if (bitmap == null || bitmap.getWidth() != width || bitmap.getHeight() != height) {
            bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888);
        }
        // ARGB_8888 is stored as R, G, B, A bytes: the library's RGBA order.
        pixels.rewind();
        pixels.limit((int) needed);
        bitmap.copyPixelsFromBuffer(pixels);
        pixels.clear();
        return true;
    }

    /** {state, instructions per second}. */
    long[] status() {
        if (vm == 0) return new long[] {Native.OFF, 0};
        Native.status(vm, statusInfo);
        return statusInfo;
    }

    String takeMessage() { return vm == 0 ? null : Native.takeMessage(vm); }
    String log() { return vm == 0 ? null : Native.log(vm); }
    void command(int command) { if (vm != 0) Native.command(vm, command); }
    void key(int usage, boolean down) { if (vm != 0) Native.hidKey(vm, usage, down); }
    void mouse(int dx, int dy, int buttons) { if (vm != 0) Native.mouse(vm, dx, dy, buttons); }
    void pointer(int x, int y, int buttons, int wheel) { if (vm != 0) Native.pointer(vm, x, y, buttons, wheel); }
    boolean pointerActive() { return vm != 0 && Native.pointerActive(vm); }
    void changeCd(String path) { if (vm != 0) Native.changeCd(vm, path); }
    void setVolume(int percent) { if (vm != 0) Native.setVolume(vm, percent); }
    void setRemote(boolean on) { if (vm != 0) Native.setRemote(vm, on); }
    String remoteUrl() { return vm == 0 ? null : Native.remoteUrl(vm); }

    /** Turns the machine off now and flushes its disks. */
    void free() {
        if (vm == 0) return;
        playing = false;
        try {
            audio.join(1000);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        Native.free(vm);
        vm = 0;
    }

    private void playAudio() {
        final int rate = 48000;
        int minimum = AudioTrack.getMinBufferSize(rate, AudioFormat.CHANNEL_OUT_STEREO,
                AudioFormat.ENCODING_PCM_16BIT);
        AudioTrack track = new AudioTrack.Builder()
                .setAudioAttributes(new AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_GAME)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build())
                .setAudioFormat(new AudioFormat.Builder().setSampleRate(rate)
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).build())
                .setBufferSizeInBytes(Math.max(minimum, rate / 10 * 4))
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                .build();
        short[] samples = new short[2 * 512];
        track.play();
        try {
            while (playing) {
                int frames = Native.audioRead(vm, samples, samples.length / 2);
                if (frames > 0) {
                    track.write(samples, 0, frames * 2, AudioTrack.WRITE_BLOCKING);
                } else {
                    Thread.sleep(4);
                }
            }
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        } finally {
            track.pause();
            track.flush();
            track.release();
        }
    }
}
