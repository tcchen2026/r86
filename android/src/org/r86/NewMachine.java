package org.r86;

import android.app.AlertDialog;
import android.net.Uri;
import android.text.Editable;
import android.text.TextWatcher;
import android.view.View;
import android.view.ViewGroup;
import android.widget.AdapterView;
import android.widget.ArrayAdapter;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.Spinner;
import android.widget.TextView;
import java.io.File;
import java.util.ArrayList;
import java.util.List;

/**
 * The handheld's and iPhone's new-machine wizard: start from a CD image,
 * from FreeDOS (included) or from an existing disk image, then choose the
 * operating system, memory, disk size and name. Windows 3.1/9x/ME CDs
 * install from FreeDOS planted on the new disk.
 */
final class NewMachine {
    private static final int CD = 0, FREEDOS = 1, DISK = 2;

    private final MainActivity app;
    private int source;
    private String iso, disk;
    private boolean nameEdited;

    NewMachine(MainActivity app) {
        this.app = app;
    }

    void begin() {
        String[] choices = {"Install from a CD image…", "FreeDOS (comes with r86)",
                "Use an existing disk image…"};
        new AlertDialog.Builder(app)
                .setTitle("New Machine")
                .setItems(choices, (d, which) -> {
                    source = which;
                    if (which == CD) {
                        app.pick(MainActivity.PICK_WIZARD_CD);
                    } else if (which == DISK) {
                        app.pick(MainActivity.PICK_WIZARD_DISK);
                    } else {
                        form("DOS");
                    }
                })
                .setNegativeButton("Cancel", null)
                .show();
    }

    /** A picked file: copy it into the library, then guess its system. */
    void picked(int request, Uri uri) {
        if (uri == null) return;
        if (request == MainActivity.PICK_WIZARD_CD) {
            app.importFile(uri, app.library.isos, file -> {
                iso = file.getPath();
                form(Native.detectIso(iso));
            });
        } else if (request == MainActivity.PICK_WIZARD_DISK) {
            app.importFile(uri, app.library.disks, file -> {
                disk = file.getPath();
                form(Native.detectDisk(disk));
            });
        }
    }

    private void form(String detected) {
        List<Library.Preset> presets = Library.presets();
        int[] memory = Library.memoryChoices();
        int chosen = 0;
        for (int i = 0; i < presets.size(); i++) {
            if (presets.get(i).name.equals(detected)) chosen = i;
        }
        LinearLayout form = Ui.column(app, android.view.Gravity.START);
        int pad = Ui.dp(app, 20);
        form.setPadding(pad, Ui.dp(app, 8), pad, 0);

        Spinner os = spinner(names(presets));
        os.setSelection(chosen);
        Spinner memorySize = spinner(sizes(memory));
        Spinner diskSize = spinner(new ArrayList<>());
        EditText name = new EditText(app);
        name.setSingleLine(true);

        if (source != FREEDOS) {
            label(form, "Operating system");
            form.addView(os);
        }
        label(form, "Memory");
        form.addView(memorySize);
        if (source != DISK) {
            label(form, "Disk size");
            form.addView(diskSize);
        }
        label(form, "Name");
        form.addView(name);

        Runnable apply = () -> {
            Library.Preset p = presets.get(os.getSelectedItemPosition());
            memorySize.setSelection(indexOf(memory, p.memoryMiB));
            List<String> disks = new ArrayList<>();
            int selected = 0;
            for (int i = 0; i < p.diskChoices.length; i++) {
                disks.add(Library.size(p.diskChoices[i]));
                if (p.diskChoices[i] == p.diskMiB) selected = i;
            }
            diskSize.setAdapter(adapter(disks));
            diskSize.setSelection(selected);
            if (!nameEdited) {
                name.setText(Native.suggestName(app.library.machines.getPath(),
                        source == FREEDOS ? "FreeDOS" : p.name));
                nameEdited = false;
            }
        };
        apply.run();
        os.setOnItemSelectedListener(new AdapterView.OnItemSelectedListener() {
            @Override
            public void onItemSelected(AdapterView<?> parent, View view, int position, long id) {
                apply.run();
            }

            @Override
            public void onNothingSelected(AdapterView<?> parent) {}
        });
        name.addTextChangedListener(new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence s, int a, int b, int c) {}
            @Override public void onTextChanged(CharSequence s, int a, int b, int c) { nameEdited = true; }
            @Override public void afterTextChanged(Editable s) {}
        });

        AlertDialog dialog = new AlertDialog.Builder(app)
                .setTitle(source == CD ? "Install from CD" : source == FREEDOS ? "FreeDOS"
                        : "Existing Disk")
                .setView(form)
                .setPositiveButton("Create and Start", null)
                .setNeutralButton("Create", null)
                .setNegativeButton("Cancel", null)
                .show();
        View.OnClickListener create = v -> {
            String title = name.getText().toString().trim();
            if (title.isEmpty()) {
                name.setError("Enter a name");
                return;
            }
            Library.Preset p = presets.get(os.getSelectedItemPosition());
            int mib = memory[memorySize.getSelectedItemPosition()];
            long diskMiB = p.diskChoices.length > 0
                    ? p.diskChoices[Math.max(0, diskSize.getSelectedItemPosition())] : p.diskMiB;
            dialog.dismiss();
            create(title, p, mib, diskMiB, v == dialog.getButton(AlertDialog.BUTTON_POSITIVE));
        };
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener(create);
        dialog.getButton(AlertDialog.BUTTON_NEUTRAL).setOnClickListener(create);
    }

    private void create(String name, Library.Preset preset, int memoryMiB, long diskMiB,
            boolean start) {
        String setup = source == FREEDOS ? "freedos" : source == CD ? preset.dosSetup : null;
        ProgressBar spinner = new ProgressBar(app);
        int pad = Ui.dp(app, 24);
        spinner.setPadding(pad, pad, pad, pad);
        AlertDialog progress = new AlertDialog.Builder(app)
                .setTitle(setup != null ? "Installing FreeDOS…" : "Creating…")
                .setView(spinner)
                .setCancelable(false)
                .show();
        String root = app.library.machines.getPath(), share = app.library.share.getPath();
        String os = source == FREEDOS ? "DOS" : preset.name;
        app.worker.execute(() -> {
            String error;
            if (setup != null) {
                error = Native.createDos(root, name, os, memoryMiB, diskMiB,
                        source == CD ? iso : null, share, setup);
            } else if (source == DISK) {
                error = Native.createExisting(root, name, os, memoryMiB, disk);
            } else {
                error = Native.create(root, name, os, memoryMiB, diskMiB, iso);
            }
            app.runOnUiThread(() -> {
                progress.dismiss();
                if (error != null) {
                    app.alert("Cannot create " + name, error);
                    return;
                }
                app.reload();
                app.select(new File(root, name).getPath(), start);
            });
        });
    }

    private void label(LinearLayout form, String text) {
        TextView label = Ui.text(app, text, 13, Ui.MUTED);
        label.setPadding(0, Ui.dp(app, 14), 0, Ui.dp(app, 2));
        form.addView(label);
    }

    private Spinner spinner(List<String> items) {
        Spinner spinner = new Spinner(app);
        spinner.setAdapter(adapter(items));
        spinner.setLayoutParams(new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        return spinner;
    }

    private ArrayAdapter<String> adapter(List<String> items) {
        ArrayAdapter<String> adapter = new ArrayAdapter<>(app,
                android.R.layout.simple_spinner_item, items);
        adapter.setDropDownViewResource(android.R.layout.simple_spinner_dropdown_item);
        return adapter;
    }

    private static List<String> names(List<Library.Preset> presets) {
        List<String> out = new ArrayList<>();
        for (Library.Preset p : presets) out.add(p.name);
        return out;
    }

    private static List<String> sizes(int[] mib) {
        List<String> out = new ArrayList<>();
        for (int m : mib) out.add(Library.size(m));
        return out;
    }

    static int indexOf(int[] values, int value) {
        int best = 0;
        for (int i = 0; i < values.length; i++) {
            if (Math.abs(values[i] - value) < Math.abs(values[best] - value)) best = i;
        }
        return best;
    }
}
