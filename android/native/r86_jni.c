// JNI for org.r86.Native over the r86 C API (apple/r86/Bridge/r86.h,
// implemented in src/frontend/apple/mod.rs). Strings cross as UTF-8 byte
// arrays: JNI's own string calls use modified UTF-8.
#include <jni.h>
#include <stdlib.h>
#include <string.h>

#include "r86.h"

#define NATIVE(name) Java_org_r86_Native_##name

// A NUL-terminated copy of a UTF-8 byte array; NULL for null.
static char *text(JNIEnv *env, jbyteArray bytes) {
    if (!bytes) return NULL;
    jsize len = (*env)->GetArrayLength(env, bytes);
    char *s = malloc((size_t)len + 1);
    if (!s) return NULL;
    (*env)->GetByteArrayRegion(env, bytes, 0, len, (jbyte *)s);
    s[len] = 0;
    return s;
}

// Takes ownership of a library string.
static jbyteArray take(JNIEnv *env, char *s) {
    if (!s) return NULL;
    jsize len = (jsize)strlen(s);
    jbyteArray out = (*env)->NewByteArray(env, len);
    if (out) (*env)->SetByteArrayRegion(env, out, 0, len, (const jbyte *)s);
    r86_string_free(s);
    return out;
}

static const R86Vm *vm(jlong handle) { return (const R86Vm *)(intptr_t)handle; }

JNIEXPORT jbyteArray JNICALL NATIVE(nLibraryList)(JNIEnv *env, jclass c, jbyteArray root) {
    char *r = text(env, root);
    jbyteArray out = take(env, r86_library_list(r));
    free(r);
    return out;
}

JNIEXPORT jbyteArray JNICALL NATIVE(nPresets)(JNIEnv *env, jclass c) {
    return take(env, r86_presets());
}

JNIEXPORT jbyteArray JNICALL NATIVE(nMemoryChoices)(JNIEnv *env, jclass c) {
    return take(env, r86_memory_choices());
}

JNIEXPORT jbyteArray JNICALL NATIVE(nDetectIso)(JNIEnv *env, jclass c, jbyteArray path) {
    char *p = text(env, path);
    jbyteArray out = take(env, r86_detect_iso(p));
    free(p);
    return out;
}

JNIEXPORT jbyteArray JNICALL NATIVE(nDetectDisk)(JNIEnv *env, jclass c, jbyteArray path) {
    char *p = text(env, path);
    jbyteArray out = take(env, r86_detect_disk(p));
    free(p);
    return out;
}

JNIEXPORT jbyteArray JNICALL NATIVE(nSuggestName)(JNIEnv *env, jclass c, jbyteArray root,
                                                 jbyteArray base) {
    char *r = text(env, root), *b = text(env, base);
    jbyteArray out = take(env, r86_library_suggest_name(r, b));
    free(r);
    free(b);
    return out;
}

JNIEXPORT jbyteArray JNICALL NATIVE(nCreate)(JNIEnv *env, jclass c, jbyteArray root,
                                            jbyteArray name, jbyteArray os, jint memory,
                                            jlong disk, jbyteArray iso) {
    char *r = text(env, root), *n = text(env, name), *o = text(env, os), *i = text(env, iso);
    jbyteArray out = take(env, r86_library_create(r, n, o, (uint32_t)memory, (uint64_t)disk, i));
    free(r);
    free(n);
    free(o);
    free(i);
    return out;
}

JNIEXPORT jbyteArray JNICALL NATIVE(nCreateDos)(JNIEnv *env, jclass c, jbyteArray root,
                                               jbyteArray name, jbyteArray os, jint memory,
                                               jlong disk, jbyteArray iso, jbyteArray share,
                                               jbyteArray setup) {
    char *r = text(env, root), *n = text(env, name), *o = text(env, os), *i = text(env, iso);
    char *s = text(env, share), *u = text(env, setup);
    jbyteArray out = take(env, r86_library_create_dos(r, n, o, (uint32_t)memory, (uint64_t)disk,
                                                      i, s, u));
    free(r);
    free(n);
    free(o);
    free(i);
    free(s);
    free(u);
    return out;
}

JNIEXPORT jbyteArray JNICALL NATIVE(nCreateExisting)(JNIEnv *env, jclass c, jbyteArray root,
                                                    jbyteArray name, jbyteArray os, jint memory,
                                                    jbyteArray disk) {
    char *r = text(env, root), *n = text(env, name), *o = text(env, os), *d = text(env, disk);
    jbyteArray out = take(env, r86_library_create_existing(r, n, o, (uint32_t)memory, d));
    free(r);
    free(n);
    free(o);
    free(d);
    return out;
}

JNIEXPORT jbyteArray JNICALL NATIVE(nSet)(JNIEnv *env, jclass c, jbyteArray directory,
                                         jbyteArray key, jbyteArray value) {
    char *d = text(env, directory), *k = text(env, key), *v = text(env, value);
    jbyteArray out = take(env, r86_library_set(d, k, v));
    free(d);
    free(k);
    free(v);
    return out;
}

JNIEXPORT jbyteArray JNICALL NATIVE(nDelete)(JNIEnv *env, jclass c, jbyteArray directory) {
    char *d = text(env, directory);
    jbyteArray out = take(env, r86_library_delete(d));
    free(d);
    return out;
}

// The handle, or 0 with the library's message in error[0].
JNIEXPORT jlong JNICALL NATIVE(nStart)(JNIEnv *env, jclass c, jbyteArray directory,
                                      jbyteArray firmware, jbyteArray logs, jint width,
                                      jint height, jobjectArray error) {
    char *d = text(env, directory), *f = text(env, firmware), *l = text(env, logs);
    char *message = NULL;
    R86Vm *started = r86_vm_start(d, f, l, (uint16_t)width, (uint16_t)height, &message, NULL);
    free(d);
    free(f);
    free(l);
    if (!started) (*env)->SetObjectArrayElement(env, error, 0, take(env, message));
    else r86_string_free(message);
    return (jlong)(intptr_t)started;
}

JNIEXPORT void JNICALL NATIVE(free)(JNIEnv *env, jclass c, jlong handle) {
    r86_vm_free((R86Vm *)(intptr_t)handle);
}

JNIEXPORT void JNICALL NATIVE(command)(JNIEnv *env, jclass c, jlong handle, jint command) {
    r86_vm_command(vm(handle), (uint32_t)command);
}

JNIEXPORT void JNICALL NATIVE(hidKey)(JNIEnv *env, jclass c, jlong handle, jint usage,
                                      jboolean down) {
    r86_vm_hid_key(vm(handle), (uint16_t)usage, down);
}

JNIEXPORT void JNICALL NATIVE(mouse)(JNIEnv *env, jclass c, jlong handle, jint dx, jint dy,
                                     jint buttons) {
    r86_vm_mouse(vm(handle), dx, dy, (uint32_t)buttons);
}

JNIEXPORT void JNICALL NATIVE(pointer)(JNIEnv *env, jclass c, jlong handle, jint x, jint y,
                                       jint buttons, jint wheel) {
    r86_vm_pointer(vm(handle), (uint16_t)x, (uint16_t)y, (uint32_t)buttons, (int16_t)wheel);
}

JNIEXPORT jboolean JNICALL NATIVE(pointerActive)(JNIEnv *env, jclass c, jlong handle) {
    return r86_vm_pointer_active(vm(handle));
}

JNIEXPORT void JNICALL NATIVE(nChangeCd)(JNIEnv *env, jclass c, jlong handle, jbyteArray path) {
    char *p = text(env, path);
    r86_vm_change_cd(vm(handle), p);
    free(p);
}

JNIEXPORT void JNICALL NATIVE(setVolume)(JNIEnv *env, jclass c, jlong handle, jint percent) {
    r86_vm_set_volume(vm(handle), (uint32_t)percent);
}

JNIEXPORT void JNICALL NATIVE(setRemote)(JNIEnv *env, jclass c, jlong handle, jboolean on) {
    r86_vm_set_remote(vm(handle), on);
}

JNIEXPORT jbyteArray JNICALL NATIVE(nRemoteUrl)(JNIEnv *env, jclass c, jlong handle) {
    return take(env, r86_vm_remote_url(vm(handle)));
}

JNIEXPORT jbyteArray JNICALL NATIVE(nLog)(JNIEnv *env, jclass c, jlong handle) {
    return take(env, r86_vm_log(vm(handle)));
}

JNIEXPORT void JNICALL NATIVE(status)(JNIEnv *env, jclass c, jlong handle, jlongArray out) {
    R86Status status;
    r86_vm_status(vm(handle), &status);
    jlong values[2] = {status.state, (jlong)status.instructions_per_second};
    (*env)->SetLongArrayRegion(env, out, 0, 2, values);
}

JNIEXPORT jbyteArray JNICALL NATIVE(nTakeMessage)(JNIEnv *env, jclass c, jlong handle) {
    return take(env, r86_vm_take_message(vm(handle)));
}

// out = {width, height, serial} of the newest frame, even when it was not copied.
JNIEXPORT jboolean JNICALL NATIVE(frame)(JNIEnv *env, jclass c, jlong handle, jlong have,
                                         jobject pixels, jlongArray out) {
    void *address = (*env)->GetDirectBufferAddress(env, pixels);
    jlong capacity = (*env)->GetDirectBufferCapacity(env, pixels);
    R86Frame frame;
    bool copied = r86_vm_frame(vm(handle), (uint64_t)have, address,
                               address && capacity > 0 ? (size_t)capacity : 0, &frame);
    jlong values[3] = {frame.width, frame.height, (jlong)frame.serial};
    (*env)->SetLongArrayRegion(env, out, 0, 3, values);
    return copied;
}

// Interleaved stereo 48 kHz frames; returns the number of frames read.
JNIEXPORT jint JNICALL NATIVE(audioRead)(JNIEnv *env, jclass c, jlong handle, jshortArray samples,
                                         jint frames) {
    jshort *data = (*env)->GetPrimitiveArrayCritical(env, samples, NULL);
    if (!data) return 0;
    size_t read = r86_vm_audio_read(vm(handle), data, (size_t)frames);
    (*env)->ReleasePrimitiveArrayCritical(env, samples, data, 0);
    return (jint)read;
}
