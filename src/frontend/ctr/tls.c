// libsysbase implements pthreads but libctru leaves its four thread-specific
// storage hooks undefined. Rust std uses them to run ELF TLS destructors.
#include <3ds.h>
#include <errno.h>
#include <limits.h>
#include <pthread.h>
#include <stdlib.h>
#include <sys/iosupport.h>

// POSIX minimum key capacity and destructor passes.
enum { KEY_COUNT = 128, DESTRUCTOR_PASSES = 4 };
typedef void (*Destructor)(void *);
static LightLock lock;
static struct Key { uint32_t id; Destructor destroy; bool used; } keys[KEY_COUNT];
static _Thread_local struct Value { uint32_t id; void *value; } local[KEY_COUNT];

int __SYSCALL(tls_create)(uint32_t *key, Destructor destroy) {
    LightLock_Lock(&lock);
    for (unsigned i = 0; i < KEY_COUNT; i++) {
        struct Key *k = &keys[i];
        if (k->used) continue;
        // A reused slot has a different ID in every already-running thread.
        k->id = k->id ? k->id + KEY_COUNT : KEY_COUNT + i;
        k->used = true;
        k->destroy = destroy;
        *key = k->id;
        LightLock_Unlock(&lock);
        return 0;
    }
    LightLock_Unlock(&lock);
    return EAGAIN;
}

int __SYSCALL(tls_delete)(uint32_t id) {
    struct Key *k = &keys[id % KEY_COUNT];
    LightLock_Lock(&lock);
    int rc = !k->used || k->id != id ? EINVAL : 0;
    if (!rc) k->used = false;
    LightLock_Unlock(&lock);
    return rc;
}

int __SYSCALL(tls_set)(uint32_t id, const void *value) {
    unsigned i = id % KEY_COUNT;
    LightLock_Lock(&lock);
    int rc = !keys[i].used || keys[i].id != id ? EINVAL : 0;
    if (!rc) local[i] = (struct Value){ id, (void *)value };
    LightLock_Unlock(&lock);
    return rc;
}

void *__SYSCALL(tls_get)(uint32_t id) {
    const struct Value *v = &local[id % KEY_COUNT];
    return v->id == id ? v->value : NULL;
}

static void cleanup(void) {
    for (unsigned pass = 0; pass < DESTRUCTOR_PASSES; pass++) {
        bool called = false;
        for (unsigned i = 0; i < KEY_COUNT; i++) {
            struct Value v = local[i];
            if (!v.value) continue;
            local[i].value = NULL;
            LightLock_Lock(&lock);
            Destructor destroy = keys[i].used && keys[i].id == v.id ? keys[i].destroy : NULL;
            LightLock_Unlock(&lock);
            if (destroy) { destroy(v.value); called = true; }
        }
        if (!called) break;
    }
}

struct Start { void *(*entry)(void *); void *arg; };
static void *run(void *param) {
    struct Start start = *(struct Start *)param;
    free(param);
    void *result = start.entry(start.arg);
    cleanup();
    return result;
}

extern int __real_pthread_create(pthread_t *, const pthread_attr_t *, void *(*)(void *), void *);
int __wrap_pthread_create(pthread_t *thread, const pthread_attr_t *attr, void *(*entry)(void *), void *arg) {
    struct Start *start = malloc(sizeof(*start));
    if (!start) return ENOMEM;
    *start = (struct Start){ entry, arg };
    int rc = __real_pthread_create(thread, attr, run, start);
    if (rc) free(start);
    return rc;
}
extern _Noreturn void __real_pthread_exit(void *);
_Noreturn void __wrap_pthread_exit(void *value) {
    cleanup();
    __real_pthread_exit(value);
}
