/* debugee: what debugserver64-test debugs with the host's gdb (TheTaaJ
   K262, debug-server-1 and -2): a call, a local variable, a second
   thread that writes a variable (a watchpoint's), a function for a
   hardware breakpoint, an exit code. Built -O0 -g and not stripped, so
   that gdb on the host has its lines and variables; the same file is on
   the machine's disk.

   It prints three ways - printf, write(1), and fputs to stderr - so
   that the test sees each reach the screen, whoever started it: the
   shell, debug or debugserver (TheTaaJ start-stdout-1). */
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <unistd.h>

/* Written by the second thread: a watchpoint's. */
static volatile int counter;
static volatile int done;

static void *worker(void *unused)
{
    counter = 7; /* line: worker's store */
    done = 1;
    return unused;
}

static int square(int n)
{
    int result = n * n; /* line: square's first */
    return result;      /* line: square's second */
}

static int twice(int n)
{
    return n + n; /* line: twice's */
}

int main(void)
{
    int answer = square(6); /* line: main's first */
    pthread_t thread;
    if (pthread_create(&thread, NULL, worker, NULL) != 0)
        return 1;
    /* Waits running, not in a system call: so that when the worker stops
       at the watchpoint, this thread stops too, at once. */
    while (!done)
        sched_yield();
    pthread_join(thread, NULL);
    answer = twice(answer) / 2;
    printf("debugee: %d\n", answer);
    fflush(stdout);
    write(1, "debugee: written\n", 17);
    fputs("debugee: to stderr\n", stderr);
    return answer - 29 + counter - 7;
}
