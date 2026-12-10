/* debugee: what debugserver64-test debugs with the host's gdb (TheTaaJ
   K262, debug-server-1): a call, a local variable, an exit code. Built
   -O0 -g and not stripped, so that gdb on the host has its lines and
   variables; the same file is on the machine's disk. */
#include <stdio.h>

static int square(int n)
{
    int result = n * n; /* line: square's first */
    return result;      /* line: square's second */
}

int main(void)
{
    int answer = square(6); /* line: main's first */
    printf("debugee: %d\n", answer);
    return answer - 29;
}
