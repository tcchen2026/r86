package org.r86;

import android.content.Context;
import android.content.res.AssetManager;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.List;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * Machines and their files. Everything lives in the app's external files
 * folder (Android/data/<app>/files), reachable over USB: VMs/ holds one
 * folder per machine with vm.toml, iso/ and vhd/ hold imported CD and disk
 * images, logs/ holds fatal error reports. The firmware, DOS kit and tools
 * disc ship as APK assets under share/ and are copied to share/ in the
 * app's private files on first start of each version.
 */
final class Library {
    static final class Machine {
        String directory, name, os, disk, iso, bootOrder, engine, error;
        int memoryMiB, volume;
        long diskMiB;
        boolean cdrom, network;

        boolean bootsFromCd() { return "cdrom".equals(bootOrder); }
    }

    static final class Preset {
        String name, dosSetup;
        int memoryMiB;
        long diskMiB;
        long[] diskChoices;

        @Override public String toString() { return name; }
    }

    final File home, machines, isos, disks, logs, share;
    final List<Machine> all = new ArrayList<>();

    Library(Context context) {
        File external = context.getExternalFilesDir(null);
        home = external != null ? external : context.getFilesDir();
        machines = new File(home, "VMs");
        isos = new File(home, "iso");
        disks = new File(home, "vhd");
        logs = new File(home, "logs");
        share = new File(context.getFilesDir(), "share");
        for (File dir : new File[] {machines, isos, disks, logs}) dir.mkdirs();
    }

    /** Copies the bundled share/ assets when this app version first runs. */
    void installShare(Context context, long version) throws IOException {
        File stamp = new File(share, ".version");
        if (stamp.isFile() && readSmall(stamp).equals(Long.toString(version))) return;
        copyAssets(context.getAssets(), "share", share);
        try (OutputStream out = new FileOutputStream(stamp)) {
            out.write(Long.toString(version).getBytes());
        }
    }

    boolean hasToolsDisc() {
        return new File(share, "r86_tools.iso").isFile();
    }

    void reload() {
        all.clear();
        String json = Native.libraryList(machines.getPath());
        try {
            JSONArray items = new JSONArray(json);
            for (int i = 0; i < items.length(); i++) {
                JSONObject o = items.getJSONObject(i);
                Machine m = new Machine();
                m.directory = o.optString("directory", "");
                m.error = o.has("error") ? o.optString("error") : null;
                m.name = o.optString("name", new File(m.directory).getName());
                m.os = o.optString("os", "");
                m.memoryMiB = o.optInt("memoryMiB");
                m.disk = o.optString("disk", "");
                m.diskMiB = o.optLong("diskMiB");
                m.iso = o.isNull("iso") ? null : o.optString("iso");
                m.cdrom = o.optBoolean("cdrom");
                m.bootOrder = o.optString("bootOrder", "disk");
                m.volume = o.optInt("volume", 100);
                m.network = o.optBoolean("network", true);
                m.engine = o.optString("engine", "auto");
                if (m.error == null) all.add(m);
            }
        } catch (JSONException e) {
            throw new IllegalStateException("Unreadable machine list", e);
        }
        all.sort((a, b) -> a.name.compareToIgnoreCase(b.name));
    }

    Machine find(String directory) {
        for (Machine m : all) if (m.directory.equals(directory)) return m;
        return null;
    }

    static List<Preset> presets() {
        List<Preset> list = new ArrayList<>();
        try {
            JSONArray items = new JSONArray(Native.presets());
            for (int i = 0; i < items.length(); i++) {
                JSONObject o = items.getJSONObject(i);
                Preset p = new Preset();
                p.name = o.getString("name");
                p.memoryMiB = o.getInt("memoryMiB");
                p.diskMiB = o.getLong("diskMiB");
                p.dosSetup = o.isNull("dosSetup") ? null : o.getString("dosSetup");
                JSONArray choices = o.getJSONArray("diskChoices");
                p.diskChoices = new long[choices.length()];
                for (int j = 0; j < choices.length(); j++) p.diskChoices[j] = choices.getLong(j);
                list.add(p);
            }
        } catch (JSONException e) {
            throw new IllegalStateException("Unreadable presets", e);
        }
        return list;
    }

    static int[] memoryChoices() {
        try {
            JSONArray items = new JSONArray(Native.memoryChoices());
            int[] out = new int[items.length()];
            for (int i = 0; i < out.length; i++) out[i] = items.getInt(i);
            return out;
        } catch (JSONException e) {
            throw new IllegalStateException("Unreadable memory choices", e);
        }
    }

    static String size(long mib) {
        return mib >= 1024 && mib % 1024 == 0 ? (mib / 1024) + " GB" : mib + " MB";
    }

    private static void copyAssets(AssetManager assets, String path, File to) throws IOException {
        String[] children = assets.list(path);
        if (children == null || children.length == 0) {
            to.getParentFile().mkdirs();
            File part = new File(to.getPath() + ".part");
            try (InputStream in = assets.open(path); OutputStream out = new FileOutputStream(part)) {
                copy(in, out);
            }
            if (!part.renameTo(to)) throw new IOException("Cannot install " + to);
            return;
        }
        to.mkdirs();
        for (String child : children) copyAssets(assets, path + "/" + child, new File(to, child));
    }

    static void copy(InputStream in, OutputStream out) throws IOException {
        byte[] buffer = new byte[1 << 16];
        for (int n; (n = in.read(buffer)) > 0; ) out.write(buffer, 0, n);
    }

    private static String readSmall(File file) throws IOException {
        try (InputStream in = new java.io.FileInputStream(file)) {
            byte[] bytes = new byte[64];
            int n = Math.max(0, in.read(bytes));
            return new String(bytes, 0, n).trim();
        }
    }
}
