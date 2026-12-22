// The C side of `ffi_abi.lu`: values narrower than 32 bits, both ways. Not
// inlined, so each one reads its register as the C ABI says it was filled.
#include <stdbool.h>
#include <stdint.h>

__attribute__((noinline)) int sx8(int8_t x) { return x; }
__attribute__((noinline)) int zx8(uint8_t x) { return x; }
__attribute__((noinline)) int sx16(int16_t x) { return x; }
__attribute__((noinline)) int zx16(uint16_t x) { return x; }
__attribute__((noinline)) int zxb(bool x) { return x; }
int8_t r8(int x) { return (int8_t)x; }
uint8_t ru8(int x) { return (uint8_t)x; }
int16_t r16(int x) { return (int16_t)x; }
bool rb(int x) { return x & 1; }
