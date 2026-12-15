package org.r86;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.RectF;
import android.view.Choreographer;
import android.view.InputDevice;
import android.view.MotionEvent;
import android.view.View;

/**
 * The guest screen. Each display frame it asks the session for a newer
 * image. Scaling follows the iPhone app: "aspect" shows CRT modes with
 * non-square pixels (200 or 400 lines) at 4:3 and other modes with square
 * pixels, "integer" uses whole multiples, "stretch" fills the view.
 *
 * Touch mode with the r86 tools helper places the pointer under the finger;
 * otherwise touches act as a trackpad when the host allows it. A physical
 * mouse is absolute with the helper, or captured for relative motion.
 */
final class GuestView extends View implements Choreographer.FrameCallback {
    interface Host extends Trackpad.Host {
        /** Touches place the pointer directly. */
        boolean touchMode();
        /** Touches on the screen act as a trackpad when not placing the pointer. */
        boolean screenTrackpad();
        String scaling();
        boolean smooth();
    }

    private final Host host;
    private final Trackpad trackpad;
    private final Paint paint = new Paint();
    private final RectF image = new RectF();
    private boolean looping, direct, rightTap;
    private long directDown;

    GuestView(Context context, Host host) {
        super(context);
        this.host = host;
        trackpad = new Trackpad(host, this);
        setFocusable(true);
        setFocusableInTouchMode(true);
    }

    @Override
    protected void onAttachedToWindow() {
        super.onAttachedToWindow();
        looping = true;
        Choreographer.getInstance().postFrameCallback(this);
    }

    @Override
    protected void onDetachedFromWindow() {
        looping = false;
        Choreographer.getInstance().removeFrameCallback(this);
        super.onDetachedFromWindow();
    }

    @Override
    public void doFrame(long frameTimeNanos) {
        if (!looping) return;
        Session session = host.session();
        if (session != null && session.poll()) invalidate();
        Choreographer.getInstance().postFrameCallback(this);
    }

    @Override
    protected void onDraw(Canvas canvas) {
        Session session = host.session();
        Bitmap bitmap = session != null ? session.bitmap() : null;
        if (bitmap == null) return;
        place(bitmap.getWidth(), bitmap.getHeight());
        paint.setFilterBitmap(host.smooth());
        canvas.drawBitmap(bitmap, null, image, paint);
    }

    private void place(int w, int h) {
        float bw = getWidth(), bh = getHeight(), iw, ih;
        String scaling = host.scaling();
        if ("stretch".equals(scaling)) {
            iw = bw;
            ih = bh;
        } else {
            float k = (float) Math.floor(Math.min(bw / w, bh / h));
            if ("integer".equals(scaling) && k >= 1) {
                iw = w * k;
                ih = h * k;
            } else {
                // CRT modes with non-square pixels fill a 4:3 screen.
                float aspect = (h == 200 || h == 400) ? 4f / 3f : (float) w / h;
                if (bw / bh > aspect) {
                    ih = bh;
                    iw = bh * aspect;
                } else {
                    iw = bw;
                    ih = bw / aspect;
                }
            }
        }
        image.set((bw - iw) / 2, (bh - ih) / 2, (bw + iw) / 2, (bh + ih) / 2);
    }

    @Override
    public boolean onTouchEvent(MotionEvent e) {
        Session session = host.session();
        if (session == null) return false;
        if (e.getToolType(0) == MotionEvent.TOOL_TYPE_MOUSE) return mouse(session, e);
        if (host.touchMode() && session.pointerActive()) return touchDirect(session, e);
        return host.screenTrackpad() && trackpad.onTouch(e);
    }

    /** The finger's place on the guest screen, 0..65535 per axis. */
    private int[] at(float x, float y) {
        float nx = image.width() > 0 ? (x - image.left) / image.width() : 0.5f;
        float ny = image.height() > 0 ? (y - image.top) / image.height() : 0.5f;
        nx = Math.max(0, Math.min(1, nx));
        ny = Math.max(0, Math.min(1, ny));
        trackpad.moveTo(nx, ny);
        return new int[] {Math.round(nx * 65535), Math.round(ny * 65535)};
    }

    private boolean touchDirect(Session session, MotionEvent e) {
        int[] p = at(e.getX(), e.getY());
        switch (e.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                direct = true;
                rightTap = false;
                directDown = e.getEventTime();
                session.pointer(p[0], p[1], 0, 0);
                session.pointer(p[0], p[1], 1, 0);
                return true;
            case MotionEvent.ACTION_POINTER_DOWN:
                // A second finger soon after the first: a right click, not a drag.
                if (e.getEventTime() - directDown < 250) {
                    rightTap = true;
                    session.pointer(p[0], p[1], 0, 0);
                }
                return true;
            case MotionEvent.ACTION_MOVE:
                if (direct && !rightTap) session.pointer(p[0], p[1], 1, 0);
                return true;
            case MotionEvent.ACTION_UP:
                if (rightTap) {
                    session.pointer(p[0], p[1], 2, 0);
                    session.pointer(p[0], p[1], 0, 0);
                    host.clicked();
                } else if (direct) {
                    session.pointer(p[0], p[1], 0, 0);
                    if (e.getEventTime() - directDown < 250) host.clicked();
                }
                direct = false;
                return true;
            case MotionEvent.ACTION_CANCEL:
                direct = false;
                session.pointer(p[0], p[1], 0, 0);
                return true;
            default:
                return true;
        }
    }

    private static int buttons(MotionEvent e) {
        int state = e.getButtonState(), out = 0;
        if ((state & MotionEvent.BUTTON_PRIMARY) != 0) out |= 1;
        if ((state & MotionEvent.BUTTON_SECONDARY) != 0) out |= 2;
        if ((state & MotionEvent.BUTTON_TERTIARY) != 0) out |= 4;
        return out;
    }

    /** A physical mouse over the screen. */
    private boolean mouse(Session session, MotionEvent e) {
        if (session.pointerActive()) {
            int[] p = at(e.getX(), e.getY());
            int wheel = 0;
            if (e.getActionMasked() == MotionEvent.ACTION_SCROLL) {
                wheel = -Math.round(e.getAxisValue(MotionEvent.AXIS_VSCROLL));
            }
            session.pointer(p[0], p[1], buttons(e), wheel);
            return true;
        }
        if (e.getActionMasked() == MotionEvent.ACTION_DOWN && !hasPointerCapture()) {
            requestFocus();
            requestPointerCapture();
        }
        return true;
    }

    @Override
    public boolean onGenericMotionEvent(MotionEvent e) {
        Session session = host.session();
        if (session != null && e.isFromSource(InputDevice.SOURCE_MOUSE)
                && session.pointerActive()) {
            return mouse(session, e);
        }
        return super.onGenericMotionEvent(e);
    }

    @Override
    public boolean onCapturedPointerEvent(MotionEvent e) {
        Session session = host.session();
        if (session == null) return false;
        if (session.pointerActive()) {
            releasePointerCapture();
            return true;
        }
        int dx = 0, dy = 0;
        for (int i = 0; i < e.getHistorySize(); i++) {
            dx += Math.round(e.getHistoricalX(i));
            dy += Math.round(e.getHistoricalY(i));
        }
        dx += Math.round(e.getX());
        dy += Math.round(e.getY());
        session.mouse(dx, dy, buttons(e));
        return true;
    }
}
