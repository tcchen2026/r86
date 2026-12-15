package org.r86;

import android.content.Context;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.RippleDrawable;
import android.content.res.ColorStateList;
import android.view.Gravity;
import android.view.View;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.TextView;

/** The app's shared look: black around the guest, translucent glass controls. */
final class Ui {
    static final int GLASS = Color.argb(150, 44, 44, 50);
    static final int GLASS_EDGE = Color.argb(60, 255, 255, 255);
    static final int KEY = Color.argb(255, 52, 52, 58);
    static final int KEY_LIT = Color.argb(255, 10, 132, 255);
    static final int ACCENT = Color.rgb(10, 132, 255);
    static final int MUTED = Color.rgb(160, 160, 170);
    static final int RUNNING = Color.rgb(48, 209, 88);
    static final int PAUSED = Color.rgb(255, 214, 10);
    static final int STOPPED = Color.rgb(120, 120, 128);
    static final int FAILED = Color.rgb(255, 69, 58);

    private Ui() {}

    static int dp(Context context, float value) {
        return Math.round(value * context.getResources().getDisplayMetrics().density);
    }

    static TextView text(Context context, CharSequence value, float size, int color) {
        TextView view = new TextView(context);
        view.setText(value);
        view.setTextSize(size);
        view.setTextColor(color);
        return view;
    }

    static TextView bold(Context context, CharSequence value, float size) {
        TextView view = text(context, value, size, Color.WHITE);
        view.setTypeface(Typeface.DEFAULT_BOLD);
        return view;
    }

    static GradientDrawable rounded(int color, float radius) {
        GradientDrawable shape = new GradientDrawable();
        shape.setColor(color);
        shape.setCornerRadius(radius);
        return shape;
    }

    /** A capsule of glass with a hairline edge. */
    static GradientDrawable capsule(Context context) {
        GradientDrawable shape = rounded(GLASS, dp(context, 23));
        shape.setStroke(Math.max(1, dp(context, 0.5f)), GLASS_EDGE);
        return shape;
    }

    /** Touch feedback over a background. */
    static void pressable(View view, GradientDrawable background) {
        view.setBackground(new RippleDrawable(ColorStateList.valueOf(Color.argb(70, 255, 255, 255)),
                background, null));
        view.setClickable(true);
    }

    /** A wide primary or secondary action. */
    static Button action(Context context, CharSequence label, boolean primary) {
        Button button = new Button(context);
        button.setText(label);
        button.setAllCaps(false);
        button.setTextSize(17);
        button.setTextColor(Color.WHITE);
        button.setMinWidth(dp(context, 220));
        pressable(button, rounded(primary ? ACCENT : KEY, dp(context, 14)));
        return button;
    }

    static LinearLayout column(Context context, int gravity) {
        LinearLayout layout = new LinearLayout(context);
        layout.setOrientation(LinearLayout.VERTICAL);
        layout.setGravity(gravity);
        return layout;
    }

    static LinearLayout row(Context context) {
        LinearLayout layout = new LinearLayout(context);
        layout.setOrientation(LinearLayout.HORIZONTAL);
        layout.setGravity(Gravity.CENTER_VERTICAL);
        return layout;
    }

    static int statusColor(int state) {
        switch (state) {
            case Native.RUNNING: return RUNNING;
            case Native.PAUSED: return PAUSED;
            case Native.FAILED: return FAILED;
            default: return STOPPED;
        }
    }
}
