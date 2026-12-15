package org.r86;

import android.annotation.SuppressLint;
import android.content.Context;
import android.graphics.Color;
import android.view.Gravity;
import android.view.MotionEvent;
import android.view.View;
import android.widget.HorizontalScrollView;
import android.widget.LinearLayout;
import android.widget.PopupMenu;
import android.widget.TextView;

/**
 * Keys a phone keyboard lacks, as on the iPhone: esc, tab, the modifiers
 * (which latch for the next key), arrows, del, and fn for F1-F12 and the
 * navigation keys. Held keys stay down while touched.
 */
final class KeyRow extends HorizontalScrollView {
    private static final String[] LABELS = {"esc", "tab", "ctrl", "alt", "win", "shift",
            "←", "↑", "↓", "→", "del"};
    private static final int[] USAGES = {Keys.ESCAPE, Keys.TAB, Keys.CTRL, Keys.ALT, Keys.GUI,
            Keys.SHIFT, Keys.LEFT, Keys.UP, Keys.DOWN, Keys.RIGHT, Keys.DELETE};

    private final Keys keys;
    private final TextView[] caps = new TextView[USAGES.length];

    KeyRow(Context context, Keys keys) {
        super(context);
        this.keys = keys;
        setHorizontalScrollBarEnabled(false);
        setFillViewport(true);
        LinearLayout row = Ui.row(context);
        row.setGravity(Gravity.CENTER);
        for (int i = 0; i < USAGES.length; i++) {
            caps[i] = cap(context, LABELS[i]);
            int usage = USAGES[i];
            if (usage >= Keys.CTRL) {
                caps[i].setOnClickListener(v -> keys.toggleLatch(usage));
            } else {
                hold(caps[i], usage);
            }
            row.addView(caps[i], params(context));
        }
        TextView fn = cap(context, "fn");
        fn.setOnClickListener(this::showFunctionKeys);
        row.addView(fn, params(context));
        addView(row);
        keys.onLatchChanged(this::refresh);
    }

    private static LinearLayout.LayoutParams params(Context context) {
        LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, Ui.dp(context, 40));
        params.setMargins(Ui.dp(context, 3), 0, Ui.dp(context, 3), 0);
        return params;
    }

    private static TextView cap(Context context, String label) {
        TextView cap = Ui.text(context, label, 15, Color.WHITE);
        cap.setGravity(Gravity.CENTER);
        cap.setMinWidth(Ui.dp(context, 44));
        cap.setPadding(Ui.dp(context, 8), 0, Ui.dp(context, 8), 0);
        cap.setBackground(Ui.rounded(Ui.KEY, Ui.dp(context, 8)));
        cap.setClickable(true);
        return cap;
    }

    @SuppressLint("ClickableViewAccessibility")
    private void hold(TextView cap, int usage) {
        cap.setOnTouchListener((v, e) -> {
            switch (e.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    lit(cap, true);
                    keys.down(usage);
                    v.performHapticFeedback(android.view.HapticFeedbackConstants.KEYBOARD_TAP);
                    return true;
                case MotionEvent.ACTION_UP:
                case MotionEvent.ACTION_CANCEL:
                    lit(cap, false);
                    keys.up(usage);
                    return true;
                default:
                    return true;
            }
        });
    }

    private void lit(TextView cap, boolean on) {
        cap.setBackground(Ui.rounded(on ? Ui.KEY_LIT : Ui.KEY, Ui.dp(getContext(), 8)));
    }

    private void refresh() {
        for (int i = 0; i < USAGES.length; i++) {
            if (USAGES[i] >= Keys.CTRL) lit(caps[i], keys.isLatched(USAGES[i]));
        }
    }

    private void showFunctionKeys(View anchor) {
        PopupMenu menu = new PopupMenu(getContext(), anchor);
        String[] names = {"Home", "End", "Page Up", "Page Down", "Insert", "Print Screen",
                "Pause"};
        int[] usages = {Keys.HOME, Keys.END, Keys.PAGE_UP, Keys.PAGE_DOWN, Keys.INSERT,
                Keys.PRINT_SCREEN, Keys.PAUSE};
        for (int i = 0; i < 12; i++) menu.getMenu().add(0, Keys.F1 + i, i, "F" + (i + 1));
        for (int i = 0; i < names.length; i++) menu.getMenu().add(0, usages[i], 12 + i, names[i]);
        menu.setOnMenuItemClickListener(item -> {
            keys.tap(item.getItemId());
            return true;
        });
        menu.show();
    }
}
