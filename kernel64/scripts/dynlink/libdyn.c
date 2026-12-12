/* libdyn.c - a shared library for imaged-test.sh (K216, shlib-2): its
 * code, its data, a pointer it holds to its own data (a relocation in
 * the library), a variable it takes from the program that loads it, and
 * a weak symbol nobody defines. */
#include "note.h"

int counter = 40;
int *counter_at = &counter;
extern int from_program;
extern int nobody __attribute__((weak));

int lib_add(int x)
{
    return x + counter + from_program;
}

int *lib_weak(void)
{
    return &nobody;
}
