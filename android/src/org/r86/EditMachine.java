package org.r86;

import android.app.AlertDialog;
import android.graphics.Color;
import android.view.Gravity;
import android.view.ViewGroup;
import android.widget.ArrayAdapter;
import android.widget.LinearLayout;
import android.widget.SeekBar;
import android.widget.Spinner;
import android.widget.Switch;
import android.widget.TextView;
import java.util.ArrayList;
import java.util.List;

/** A machine's settings, as on the iPhone; changes apply at its next start. */
final class EditMachine {
    private static final String[] ENGINES = {"auto", "jit", "interpreter"};
    private static final String[] ENGINE_NAMES = {"Auto", "JIT", "Interpreter (slow)"};

    private final MainActivity app;
    private final Library.Machine machine;

    EditMachine(MainActivity app, Library.Machine machine) {
        this.app = app;
        this.machine = machine;
    }

    void show() {
        List<Library.Preset> presets = Library.presets();
        int[] memory = Library.memoryChoices();
        LinearLayout form = Ui.column(app, Gravity.START);
        int pad = Ui.dp(app, 20);
        form.setPadding(pad, Ui.dp(app, 8), pad, 0);

        List<String> osNames = new ArrayList<>();
        int osIndex = 0;
        for (int i = 0; i < presets.size(); i++) {
            osNames.add(presets.get(i).name);
            if (presets.get(i).name.equals(machine.os)) osIndex = i;
        }
        Spinner os = spinner(osNames, osIndex);
        int engineIndex = 0;
        for (int i = 0; i < ENGINES.length; i++) if (ENGINES[i].equals(machine.engine)) engineIndex = i;
        Spinner engine = spinner(java.util.Arrays.asList(ENGINE_NAMES), engineIndex);
        List<String> sizes = new ArrayList<>();
        for (int m : memory) sizes.add(Library.size(m));
        Spinner memorySize = spinner(sizes, NewMachine.indexOf(memory, machine.memoryMiB));
        Switch cd = toggle("Start from the CD", machine.bootsFromCd());
        Switch network = toggle("Network", machine.network);
        SeekBar volume = new SeekBar(app);
        volume.setMax(100);
        volume.setProgress(machine.volume);

        label(form, "Operating system");
        form.addView(os);
        label(form, "CPU");
        form.addView(engine);
        label(form, "Memory");
        form.addView(memorySize);
        form.addView(cd);
        form.addView(network);
        label(form, "Volume");
        form.addView(volume);
        TextView note = Ui.text(app, "Changes apply the next time " + machine.name + " starts.",
                13, Ui.MUTED);
        note.setPadding(0, Ui.dp(app, 12), 0, 0);
        form.addView(note);

        new AlertDialog.Builder(app)
                .setTitle(machine.name)
                .setView(form)
                .setPositiveButton("Save", (d, w) -> {
                    List<String[]> changes = new ArrayList<>();
                    String newOs = presets.get(os.getSelectedItemPosition()).name;
                    if (!newOs.equals(machine.os)) changes.add(new String[] {"os", newOs});
                    String newEngine = ENGINES[engine.getSelectedItemPosition()];
                    if (!newEngine.equals(machine.engine)) {
                        changes.add(new String[] {"cpu-engine", newEngine});
                    }
                    int mib = memory[memorySize.getSelectedItemPosition()];
                    if (mib != machine.memoryMiB) {
                        changes.add(new String[] {"memory-mib", Integer.toString(mib)});
                    }
                    if (cd.isChecked() != machine.bootsFromCd()) {
                        changes.add(new String[] {"boot-order", cd.isChecked() ? "cdrom" : "disk"});
                    }
                    if (network.isChecked() != machine.network) {
                        changes.add(new String[] {"network", Boolean.toString(network.isChecked())});
                    }
                    if (volume.getProgress() != machine.volume) {
                        changes.add(new String[] {"volume", Integer.toString(volume.getProgress())});
                        Session s = app.session();
                        if (s != null && s.directory.equals(machine.directory)) {
                            s.setVolume(volume.getProgress());
                        }
                    }
                    for (String[] change : changes) {
                        String error = Native.set(machine.directory, change[0], change[1]);
                        if (error != null) {
                            app.alert("Cannot change " + machine.name, error);
                            break;
                        }
                    }
                    app.reload();
                    app.render();
                })
                .setNeutralButton("Delete…", (d, w) -> confirmDelete())
                .setNegativeButton("Cancel", null)
                .show();
    }

    private void confirmDelete() {
        Session s = app.session();
        if (s != null && s.directory.equals(machine.directory)) {
            app.alert("Turn off " + machine.name + " first", "A running machine cannot be deleted.");
            return;
        }
        new AlertDialog.Builder(app)
                .setTitle("Delete " + machine.name + "?")
                .setMessage("Its disk and settings are removed. This cannot be undone.")
                .setPositiveButton("Delete", (d, w) -> {
                    String error = Native.delete(machine.directory);
                    if (error != null) app.alert("Cannot delete " + machine.name, error);
                    app.reload();
                    app.render();
                })
                .setNegativeButton("Cancel", null)
                .show();
    }

    private void label(LinearLayout form, String text) {
        TextView label = Ui.text(app, text, 13, Ui.MUTED);
        label.setPadding(0, Ui.dp(app, 14), 0, Ui.dp(app, 2));
        form.addView(label);
    }

    private Switch toggle(String text, boolean on) {
        Switch toggle = new Switch(app);
        toggle.setText(text);
        toggle.setTextColor(Color.WHITE);
        toggle.setChecked(on);
        toggle.setPadding(0, Ui.dp(app, 12), 0, 0);
        return toggle;
    }

    private Spinner spinner(List<String> items, int selected) {
        Spinner spinner = new Spinner(app);
        ArrayAdapter<String> adapter = new ArrayAdapter<>(app,
                android.R.layout.simple_spinner_item, items);
        adapter.setDropDownViewResource(android.R.layout.simple_spinner_dropdown_item);
        spinner.setAdapter(adapter);
        spinner.setSelection(selected);
        spinner.setLayoutParams(new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        return spinner;
    }
}
