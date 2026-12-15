package org.r86;

import android.view.MotionEvent;
import android.view.View;

/**
 * Touches as a laptop trackpad (as on the iPhone): one finger moves the
 * pointer, a tap clicks, a two-finger tap right-clicks, a double tap held
 * down drags, and two fingers scroll.
 *
 * While the guest's r86 tools helper runs, the pointer is absolute: this
 * keeps the position and sends it, so scrolling works and the guest's mouse
 * acceleration stays out of the way. Without the helper it sends PS/2
 * motion, with no wheel.
 */
final class Trackpad {
    interface Host {
        Session session();
        /** Pointer speed multiplier from Settings. */
        float speed();
        /** A click was sent. */
        void clicked();
    }

    private static final long TAP_MS = 280, DOUBLE_TAP_MS = 320;

    private final Host host;
    private final float span;   // finger travel across the whole guest screen at speed 1
    private final float slop;   // movement that is not a tap
    private final float notch;  // two-finger travel per wheel step
    private float lastX, lastY, travel, wheel, remainderX, remainderY;
    private float x = 0.5f, y = 0.5f;
    private long downTime, lastTapTime;
    private float lastTapX, lastTapY;
    private int fingers, buttons;
    private boolean dragging;

    Trackpad(Host host, View view) {
        this.host = host;
        span = Ui.dp(view.getContext(), 420);
        slop = Ui.dp(view.getContext(), 10);
        notch = Ui.dp(view.getContext(), 18);
    }

    boolean onTouch(MotionEvent e) {
        Session session = host.session();
        if (session == null) return false;
        switch (e.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                fingers = 1;
                downTime = e.getEventTime();
                travel = 0;
                wheel = 0;
                lastX = e.getX();
                lastY = e.getY();
                if (downTime - lastTapTime < DOUBLE_TAP_MS
                        && Math.hypot(lastX - lastTapX, lastY - lastTapY) < 4 * slop) {
                    dragging = true;
                    send(session, 0, 0, 1);
                }
                return true;
            case MotionEvent.ACTION_POINTER_DOWN:
                fingers = Math.max(fingers, e.getPointerCount());
                lastX = centroidX(e);
                lastY = centroidY(e);
                return true;
            case MotionEvent.ACTION_POINTER_UP:
                // Continue from the remaining fingers without a jump.
                lastX = centroidX(e, e.getActionIndex());
                lastY = centroidY(e, e.getActionIndex());
                return true;
            case MotionEvent.ACTION_MOVE: {
                float cx = centroidX(e), cy = centroidY(e);
                float dx = cx - lastX, dy = cy - lastY;
                lastX = cx;
                lastY = cy;
                travel += Math.abs(dx) + Math.abs(dy);
                if (e.getPointerCount() >= 2) {
                    scroll(session, dy);
                } else {
                    move(session, dx, dy);
                }
                return true;
            }
            case MotionEvent.ACTION_UP: {
                long held = e.getEventTime() - downTime;
                if (dragging) {
                    dragging = false;
                    send(session, 0, 0, buttons & ~1);
                } else if (held < TAP_MS && travel < slop) {
                    int button = fingers >= 2 ? 2 : 1;
                    send(session, 0, 0, buttons | button);
                    send(session, 0, 0, buttons & ~button);
                    host.clicked();
                    if (button == 1) {
                        lastTapTime = e.getEventTime();
                        lastTapX = e.getX();
                        lastTapY = e.getY();
                    }
                }
                fingers = 0;
                return true;
            }
            case MotionEvent.ACTION_CANCEL:
                dragging = false;
                fingers = 0;
                if (buttons != 0) send(session, 0, 0, 0);
                return true;
            default:
                return false;
        }
    }

    /** Places the absolute pointer, e.g. after a direct touch. */
    void moveTo(float nx, float ny) {
        x = clamp(nx);
        y = clamp(ny);
    }

    private void move(Session session, float dx, float dy) {
        float scale = host.speed() / span;
        if (session.pointerActive()) {
            x = clamp(x + dx * scale);
            y = clamp(y + dy * scale);
            session.pointer(Math.round(x * 65535), Math.round(y * 65535), buttons, 0);
            return;
        }
        // PS/2 counts: a full span crosses about 640 guest pixels at speed 1.
        remainderX += dx * scale * 640;
        remainderY += dy * scale * 640;
        int mx = (int) remainderX, my = (int) remainderY;
        remainderX -= mx;
        remainderY -= my;
        if (mx != 0 || my != 0) session.mouse(mx, my, buttons);
    }

    private void scroll(Session session, float dy) {
        if (!session.pointerActive()) return;
        wheel -= dy;
        int steps = (int) (wheel / notch);
        if (steps == 0) return;
        wheel -= steps * notch;
        session.pointer(Math.round(x * 65535), Math.round(y * 65535), buttons, steps);
    }

    private void send(Session session, int dx, int dy, int newButtons) {
        buttons = newButtons;
        if (session.pointerActive()) {
            session.pointer(Math.round(x * 65535), Math.round(y * 65535), buttons, 0);
        } else {
            session.mouse(dx, dy, buttons);
        }
    }

    private static float clamp(float v) {
        return Math.max(0, Math.min(1, v));
    }

    private static float centroidX(MotionEvent e) { return centroidX(e, -1); }
    private static float centroidY(MotionEvent e) { return centroidY(e, -1); }

    private static float centroidX(MotionEvent e, int skip) {
        float sum = 0;
        int n = 0;
        for (int i = 0; i < e.getPointerCount(); i++) {
            if (i == skip) continue;
            sum += e.getX(i);
            n++;
        }
        return n == 0 ? e.getX() : sum / n;
    }

    private static float centroidY(MotionEvent e, int skip) {
        float sum = 0;
        int n = 0;
        for (int i = 0; i < e.getPointerCount(); i++) {
            if (i == skip) continue;
            sum += e.getY(i);
            n++;
        }
        return n == 0 ? e.getY() : sum / n;
    }
}
