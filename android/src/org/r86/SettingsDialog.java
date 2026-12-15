package org.r86;

import android.app.AlertDialog;
import android.content.SharedPreferences;
import android.graphics.Color;
import android.view.Gravity;
import android.widget.LinearLayout;
import android.widget.RadioButton;
import android.widget.RadioGroup;
import android.widget.SeekBar;
import android.widget.Switch;
import android.widget.TextView;

/** App settings: how the screen scales and how touch input feels. */
final class SettingsDialog {
    private static final String[] SCALING = {"aspect", "integer", "stretch"};
    private static final String[] SCALING_NAMES = {"Keep aspect", "Whole multiples", "Stretch"};

    private SettingsDialog() {}

    static void show(MainActivity app) {
        SharedPreferences prefs = app.prefs;
        LinearLayout form = Ui.column(app, Gravity.START);
        int pad = Ui.dp(app, 20);
        form.setPadding(pad, Ui.dp(app, 8), pad, 0);

        form.addView(label(app, "Screen"));
        RadioGroup scaling = new RadioGroup(app);
        String current = prefs.getString("scaling", "aspect");
        for (int i = 0; i < SCALING.length; i++) {
            RadioButton option = new RadioButton(app);
            option.setId(i + 1);
            option.setText(SCALING_NAMES[i]);
            option.setTextColor(Color.WHITE);
            option.setChecked(SCALING[i].equals(current));
            scaling.addView(option);
        }
        form.addView(scaling);
        Switch smooth = toggle(app, "Smooth scaling", prefs.getBoolean("smooth", true));
        form.addView(smooth);
        Switch speed = toggle(app, "Show speed", prefs.getBoolean("showSpeed", false));
        form.addView(speed);

        form.addView(label(app, "Pointer speed"));
        SeekBar pointer = new SeekBar(app);
        pointer.setMax(25);  // 0.5x to 3x in steps of 0.1
        pointer.setProgress(Math.round((prefs.getFloat("pointerSpeed", 1f) - 0.5f) * 10));
        form.addView(pointer);
        Switch haptics = toggle(app, "Haptics", prefs.getBoolean("haptics", true));
        form.addView(haptics);

        TextView about = Ui.text(app, "Machines are kept in " + app.library.machines.getPath()
                + ". Copy disk and CD images there over USB.", 13, Ui.MUTED);
        about.setPadding(0, Ui.dp(app, 16), 0, 0);
        form.addView(about);

        new AlertDialog.Builder(app)
                .setTitle("Settings")
                .setView(form)
                .setPositiveButton("Done", (d, w) -> {
                    int chosen = scaling.getCheckedRadioButtonId() - 1;
                    prefs.edit()
                            .putString("scaling", chosen >= 0 ? SCALING[chosen] : "aspect")
                            .putBoolean("smooth", smooth.isChecked())
                            .putBoolean("showSpeed", speed.isChecked())
                            .putFloat("pointerSpeed", 0.5f + pointer.getProgress() / 10f)
                            .putBoolean("haptics", haptics.isChecked())
                            .apply();
                    app.render();
                })
                .show();
    }

    private static TextView label(MainActivity app, String text) {
        TextView label = Ui.text(app, text, 13, Ui.MUTED);
        label.setPadding(0, Ui.dp(app, 14), 0, Ui.dp(app, 2));
        return label;
    }

    private static Switch toggle(MainActivity app, String text, boolean on) {
        Switch toggle = new Switch(app);
        toggle.setText(text);
        toggle.setTextColor(Color.WHITE);
        toggle.setChecked(on);
        toggle.setPadding(0, Ui.dp(app, 12), 0, 0);
        return toggle;
    }
}
