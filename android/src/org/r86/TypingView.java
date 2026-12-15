package org.r86;

import android.content.Context;
import android.text.InputType;
import android.view.KeyEvent;
import android.view.View;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;

/**
 * Receives the on-screen keyboard. It asks for a plain terminal-style
 * keyboard; typed text becomes US-layout key presses and the keyboard's
 * own keys (backspace, enter, arrows) pass through as keys.
 */
final class TypingView extends View {
    private final Keys keys;

    TypingView(Context context, Keys keys) {
        super(context);
        this.keys = keys;
        setFocusable(true);
        setFocusableInTouchMode(true);
    }

    void show(boolean up) {
        InputMethodManager imm = getContext().getSystemService(InputMethodManager.class);
        if (up) {
            requestFocus();
            imm.showSoftInput(this, InputMethodManager.SHOW_IMPLICIT);
        } else {
            imm.hideSoftInputFromWindow(getWindowToken(), 0);
        }
    }

    @Override
    public boolean onCheckIsTextEditor() {
        return true;
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo info) {
        info.inputType = InputType.TYPE_NULL;
        info.imeOptions = EditorInfo.IME_FLAG_NO_FULLSCREEN | EditorInfo.IME_FLAG_NO_EXTRACT_UI;
        return new BaseInputConnection(this, false) {
            @Override
            public boolean commitText(CharSequence text, int newCursorPosition) {
                for (int i = 0; i < text.length(); i++) keys.type(text.charAt(i));
                return true;
            }

            @Override
            public boolean deleteSurroundingText(int before, int after) {
                for (int i = 0; i < before; i++) keys.tap(Keys.BACKSPACE);
                for (int i = 0; i < after; i++) keys.tap(Keys.DELETE);
                return true;
            }

            @Override
            public boolean sendKeyEvent(KeyEvent event) {
                int usage = Keys.usage(event.getKeyCode());
                if (usage == 0) return super.sendKeyEvent(event);
                if (event.getAction() == KeyEvent.ACTION_DOWN) {
                    keys.down(usage);
                } else if (event.getAction() == KeyEvent.ACTION_UP) {
                    keys.up(usage);
                }
                return true;
            }
        };
    }
}
