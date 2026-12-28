//! The i686 static binary links mimalloc 3.7's C11 64-bit atomics against rustc's
//! self-contained musl, which has no `libatomic`. On i386, clang/zig lowers a
//! potentially misaligned 64-bit atomic load to `__atomic_load`; this supplies it
//! with `lock cmpxchg8b` (a 64-bit compare-exchange with zero expected/desired
//! returns the current value unchanged). Only x86 (i686) builds include this file.

#if defined(__i386__)
#include <stddef.h>
#include <stdint.h>

#if defined(__clang__)
#pragma clang diagnostic ignored "-Wsync-alignment"
#endif

void uniwrt_atomic_load(size_t size, const void *ptr, void *ret, int memorder)
    __asm__("__atomic_load");
void uniwrt_atomic_load(size_t size, const void *ptr, void *ret, int memorder) {
  (void)memorder;
  switch (size) {
    case 1:
      *(uint8_t *)ret = *(const volatile uint8_t *)ptr;
      break;
    case 2:
      *(uint16_t *)ret = *(const volatile uint16_t *)ptr;
      break;
    case 4:
      *(uint32_t *)ret = *(const volatile uint32_t *)ptr;
      break;
    case 8: {
      const uint64_t value = __sync_val_compare_and_swap(
          (volatile uint64_t *)(uintptr_t)ptr, (uint64_t)0, (uint64_t)0);
      *(uint64_t *)ret = value;
      break;
    }
    default:
      // No wider scalar atomics are used by the allocator; fail loudly if that changes.
      __builtin_trap();
  }
}
#endif
