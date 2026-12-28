#pragma once

#include <stdbool.h>
#include <stdint.h>
#include <stddef.h>

void say(const char *text);
void fail(const char *what, int code) __attribute__((noreturn));
#define CHECK(call) do { int rc = (call); if (rc) fail(#call, rc); } while (0)

void nest_init(void);
void nest_probe(void);
void nest_report(void);
void card_probe(bool write_test);
typedef void (*nest_draw_t)(const void *, uint16_t *);
bool nest_ready(void);
void nest_submit(const void *snapshot, nest_draw_t draw);
uint32_t nest_input(void);
uint32_t card_open(const char *path, bool writable);
void card_check(uint8_t *buffer, size_t chunk);
int32_t card_read(uint32_t sector, uint8_t *dest, size_t len);
int32_t card_write(uint32_t sector, const uint8_t *src, size_t len);
int32_t card_flush(void);
