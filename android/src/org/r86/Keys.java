package org.r86;

import android.util.SparseIntArray;
import android.view.KeyEvent;

/**
 * Keyboard input as USB HID usages (keyboard page), the r86 library's key
 * codes. Key row modifiers latch: the next key carries them, then they clear.
 */
final class Keys {
    static final int ENTER = 0x28, ESCAPE = 0x29, BACKSPACE = 0x2a, TAB = 0x2b, SPACE = 0x2c;
    static final int F1 = 0x3a, INSERT = 0x49, HOME = 0x4a, PAGE_UP = 0x4b, DELETE = 0x4c,
            END = 0x4d, PAGE_DOWN = 0x4e, RIGHT = 0x4f, LEFT = 0x50, DOWN = 0x51, UP = 0x52;
    static final int PRINT_SCREEN = 0x46, PAUSE = 0x48;
    static final int CTRL = 0xe0, SHIFT = 0xe1, ALT = 0xe2, GUI = 0xe3;

    private static final SparseIntArray ANDROID = new SparseIntArray();
    // US layout: HID usage per ASCII character, with SHIFTED marking a shifted key.
    private static final int SHIFTED = 0x100;
    private static final int[] ASCII = new int[128];

    static {
        for (int i = 0; i < 26; i++) ANDROID.put(KeyEvent.KEYCODE_A + i, 0x04 + i);
        for (int i = 1; i <= 9; i++) ANDROID.put(KeyEvent.KEYCODE_1 + i - 1, 0x1e + i - 1);
        ANDROID.put(KeyEvent.KEYCODE_0, 0x27);
        int[][] table = {
            {KeyEvent.KEYCODE_ENTER, ENTER}, {KeyEvent.KEYCODE_ESCAPE, ESCAPE},
            {KeyEvent.KEYCODE_DEL, BACKSPACE}, {KeyEvent.KEYCODE_TAB, TAB},
            {KeyEvent.KEYCODE_SPACE, SPACE}, {KeyEvent.KEYCODE_MINUS, 0x2d},
            {KeyEvent.KEYCODE_EQUALS, 0x2e}, {KeyEvent.KEYCODE_LEFT_BRACKET, 0x2f},
            {KeyEvent.KEYCODE_RIGHT_BRACKET, 0x30}, {KeyEvent.KEYCODE_BACKSLASH, 0x31},
            {KeyEvent.KEYCODE_SEMICOLON, 0x33}, {KeyEvent.KEYCODE_APOSTROPHE, 0x34},
            {KeyEvent.KEYCODE_GRAVE, 0x35}, {KeyEvent.KEYCODE_COMMA, 0x36},
            {KeyEvent.KEYCODE_PERIOD, 0x37}, {KeyEvent.KEYCODE_SLASH, 0x38},
            {KeyEvent.KEYCODE_CAPS_LOCK, 0x39}, {KeyEvent.KEYCODE_SYSRQ, PRINT_SCREEN},
            {KeyEvent.KEYCODE_SCROLL_LOCK, 0x47}, {KeyEvent.KEYCODE_BREAK, PAUSE},
            {KeyEvent.KEYCODE_INSERT, INSERT}, {KeyEvent.KEYCODE_MOVE_HOME, HOME},
            {KeyEvent.KEYCODE_PAGE_UP, PAGE_UP}, {KeyEvent.KEYCODE_FORWARD_DEL, DELETE},
            {KeyEvent.KEYCODE_MOVE_END, END}, {KeyEvent.KEYCODE_PAGE_DOWN, PAGE_DOWN},
            {KeyEvent.KEYCODE_DPAD_RIGHT, RIGHT}, {KeyEvent.KEYCODE_DPAD_LEFT, LEFT},
            {KeyEvent.KEYCODE_DPAD_DOWN, DOWN}, {KeyEvent.KEYCODE_DPAD_UP, UP},
            {KeyEvent.KEYCODE_NUM_LOCK, 0x53}, {KeyEvent.KEYCODE_NUMPAD_DIVIDE, 0x54},
            {KeyEvent.KEYCODE_NUMPAD_MULTIPLY, 0x55}, {KeyEvent.KEYCODE_NUMPAD_SUBTRACT, 0x56},
            {KeyEvent.KEYCODE_NUMPAD_ADD, 0x57}, {KeyEvent.KEYCODE_NUMPAD_ENTER, 0x58},
            {KeyEvent.KEYCODE_NUMPAD_0, 0x62}, {KeyEvent.KEYCODE_NUMPAD_DOT, 0x63},
            {KeyEvent.KEYCODE_MENU, 0x65}, {KeyEvent.KEYCODE_CTRL_LEFT, CTRL},
            {KeyEvent.KEYCODE_SHIFT_LEFT, SHIFT}, {KeyEvent.KEYCODE_ALT_LEFT, ALT},
            {KeyEvent.KEYCODE_META_LEFT, GUI}, {KeyEvent.KEYCODE_CTRL_RIGHT, 0xe4},
            {KeyEvent.KEYCODE_SHIFT_RIGHT, 0xe5}, {KeyEvent.KEYCODE_ALT_RIGHT, 0xe6},
            {KeyEvent.KEYCODE_META_RIGHT, 0xe7},
        };
        for (int[] pair : table) ANDROID.put(pair[0], pair[1]);
        for (int i = 0; i < 9; i++) ANDROID.put(KeyEvent.KEYCODE_NUMPAD_1 + i, 0x59 + i);
        for (int i = 0; i < 12; i++) ANDROID.put(KeyEvent.KEYCODE_F1 + i, F1 + i);

        for (int i = 0; i < 26; i++) {
            ASCII['a' + i] = 0x04 + i;
            ASCII['A' + i] = (0x04 + i) | SHIFTED;
        }
        String digits = "1234567890", shifted = "!@#$%^&*()";
        for (int i = 0; i < 10; i++) {
            ASCII[digits.charAt(i)] = 0x1e + i;
            ASCII[shifted.charAt(i)] = (0x1e + i) | SHIFTED;
        }
        String plain = "-=[]\\;'`,./", upper = "_+{}|:\"~<>?";
        int[] usages = {0x2d, 0x2e, 0x2f, 0x30, 0x31, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38};
        for (int i = 0; i < usages.length; i++) {
            ASCII[plain.charAt(i)] = usages[i];
            ASCII[upper.charAt(i)] = usages[i] | SHIFTED;
        }
        ASCII[' '] = SPACE;
        ASCII['\n'] = ENTER;
        ASCII['\t'] = TAB;
    }

    /** The HID usage of an Android key code, or 0. */
    static int usage(int keyCode) {
        return ANDROID.get(keyCode);
    }

    private Session session;
    private int latched;  // bit per modifier usage - CTRL
    private Runnable latchChanged = () -> {};

    void attach(Session session) {
        releaseAll();
        this.session = session;
    }

    void onLatchChanged(Runnable listener) {
        latchChanged = listener;
    }

    boolean isLatched(int modifier) {
        return (latched & (1 << (modifier - CTRL))) != 0;
    }

    void toggleLatch(int modifier) {
        latched ^= 1 << (modifier - CTRL);
        latchChanged.run();
    }

    /** A key pressed or released without the key row's latches. */
    void raw(int usage, boolean down) {
        if (session != null && usage != 0) session.key(usage, down);
    }

    /** One stroke carrying the latched modifiers, which then clear. */
    void tap(int usage) {
        down(usage);
        up(usage);
    }

    void down(int usage) {
        for (int m = CTRL; m <= GUI; m++) if (isLatched(m)) raw(m, true);
        raw(usage, true);
    }

    void up(int usage) {
        raw(usage, false);
        boolean any = latched != 0;
        for (int m = GUI; m >= CTRL; m--) if (isLatched(m)) raw(m, false);
        latched = 0;
        if (any) latchChanged.run();
    }

    /** Types one character on the US layout; false if it has no key. */
    boolean type(char c) {
        int code = c < 128 ? ASCII[c] : 0;
        if (code == 0) return false;
        boolean shift = (code & SHIFTED) != 0 && !isLatched(SHIFT);
        if (shift) raw(SHIFT, true);
        tap(code & 0xff);
        if (shift) raw(SHIFT, false);
        return true;
    }

    void releaseAll() {
        if (session != null) {
            for (int m = CTRL; m <= GUI; m++) raw(m, false);
            session.command(Native.RELEASE_INPUT);
        }
        if (latched != 0) {
            latched = 0;
            latchChanged.run();
        }
    }
}
