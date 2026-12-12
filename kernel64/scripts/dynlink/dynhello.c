/* dynhello.c - a program linked against libdyn.so, for imaged-test.sh
 * (K216, shlib-2). No libc: it writes to the kernel's log and exits by
 * the system calls themselves (debug_write is 1, exit 0). It says 42 if
 * every kind of reference into and out of its library was linked right:
 * a call through a pointer to the library's function, the library's
 * pointer to its own counter, the program's variable the library reads,
 * and a weak symbol nobody has, which must be 0. */
#include "note.h"

extern int lib_add(int);
extern int *lib_weak(void);
extern int *counter_at;
int from_program = 2;
int (*function)(int) = lib_add;

static long call(long number, long a, long b)
{
    long result;
#if defined(__x86_64__)
    __asm__ volatile("syscall" : "=a"(result) : "a"(number), "D"(a), "S"(b), "d"(0L) : "rcx", "r11", "memory");
#else
    register long x8 __asm__("x8") = number;
    register long x0 __asm__("x0") = a;
    register long x1 __asm__("x1") = b;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1) : "memory");
    result = x0;
#endif
    return result;
}

void _start(void)
{
    int value = function(0) + *counter_at - 40 + (lib_weak() == 0 ? 0 : 1000);
    char line[] = "dynhello: 00 from libdyn.so\n";
    line[10] = (char)('0' + value / 10 % 10);
    line[11] = (char)('0' + value % 10);
    call(1, (long)line, sizeof line - 1);
    call(0, value == 42 ? 0 : 1, 0);
    for (;;) {
    }
}
