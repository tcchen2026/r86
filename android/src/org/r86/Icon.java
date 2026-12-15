package org.r86;

import android.graphics.Canvas;
import android.graphics.ColorFilter;
import android.graphics.Paint;
import android.graphics.PixelFormat;
import android.graphics.Rect;
import android.graphics.RectF;
import android.graphics.drawable.Drawable;

/** Line icons for the control capsule, drawn in a 24-unit box. */
final class Icon extends Drawable {
    static final int POWER = 0, KEYBOARD = 1, TOUCH = 2, TRACKPAD = 3, MORE = 4, CHEVRON = 5,
            PLAY = 6;

    private final int kind;
    private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);

    Icon(int kind, int color) {
        this.kind = kind;
        paint.setColor(color);
        paint.setStyle(Paint.Style.STROKE);
        paint.setStrokeCap(Paint.Cap.ROUND);
        paint.setStrokeJoin(Paint.Join.ROUND);
    }

    @Override
    public void draw(Canvas canvas) {
        Rect b = getBounds();
        float u = Math.min(b.width(), b.height()) / 24f;
        canvas.save();
        canvas.translate(b.exactCenterX() - 12 * u, b.exactCenterY() - 12 * u);
        canvas.scale(u, u);
        paint.setStrokeWidth(2f);
        paint.setStyle(Paint.Style.STROKE);
        switch (kind) {
            case POWER:
                canvas.drawArc(new RectF(4.5f, 5f, 19.5f, 20f), -60, 300, false, paint);
                canvas.drawLine(12, 3, 12, 11, paint);
                break;
            case KEYBOARD:
                canvas.drawRoundRect(new RectF(2.5f, 6f, 21.5f, 18f), 2.5f, 2.5f, paint);
                paint.setStyle(Paint.Style.FILL);
                for (int row = 0; row < 2; row++) {
                    for (int col = 0; col < 5; col++) {
                        canvas.drawCircle(6 + col * 3f, 9.5f + row * 3f, 0.9f, paint);
                    }
                }
                paint.setStyle(Paint.Style.STROKE);
                canvas.drawLine(8, 15, 16, 15, paint);
                break;
            case TOUCH:
                canvas.drawCircle(12, 9, 4.5f, paint);
                canvas.drawLine(12, 13.5f, 12, 21, paint);
                canvas.drawLine(8.5f, 17.5f, 15.5f, 17.5f, paint);
                break;
            case TRACKPAD:
                canvas.drawRoundRect(new RectF(3, 4, 21, 20), 3, 3, paint);
                canvas.drawLine(3, 15, 21, 15, paint);
                canvas.drawLine(12, 15, 12, 20, paint);
                break;
            case MORE:
                paint.setStyle(Paint.Style.FILL);
                for (int i = 0; i < 3; i++) canvas.drawCircle(6 + i * 6, 12, 1.8f, paint);
                break;
            case CHEVRON:
                canvas.drawLine(7, 10, 12, 15, paint);
                canvas.drawLine(12, 15, 17, 10, paint);
                break;
            case PLAY: {
                paint.setStyle(Paint.Style.FILL);
                android.graphics.Path path = new android.graphics.Path();
                path.moveTo(8, 5);
                path.lineTo(19, 12);
                path.lineTo(8, 19);
                path.close();
                canvas.drawPath(path, paint);
                break;
            }
            default:
                break;
        }
        canvas.restore();
    }

    @Override public void setAlpha(int alpha) { paint.setAlpha(alpha); }
    @Override public void setColorFilter(ColorFilter filter) { paint.setColorFilter(filter); }
    @Override public int getOpacity() { return PixelFormat.TRANSLUCENT; }
}
