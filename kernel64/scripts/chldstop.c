/* chldstop - SIGCHLD on a child's stop and continue (K45, k45-chld-1).
 *
 *   chldstop      every check below, in order; exit code 0 if all
 *                 passed, 1 if not
 *
 * The kernel's half of POSIX's "a parent is sent SIGCHLD when its child
 * stops or continues": libc asks for SIGCHLD at a child's end when it
 * starts one (PROCESS_NOTIFY), and the kernel sends that watcher SIGCHLD
 * at each stop and continue too, unless it said SIGNAL_NOCLDSTOP (call
 * 98, POSIX's SA_NOCLDSTOP - which libc's sigaction is to pass on; until
 * it does, this program makes the call itself). It starts `forever spin`
 * and counts its SIGCHLDs with a handler:
 *
 * 1. SIGSTOP to the child: one SIGCHLD.
 * 2. SIGCONT: one more.
 * 3. SIGNAL_NOCLDSTOP on: a stop and a continue send none.
 * 4. SIGNAL_NOCLDSTOP off again: a stop sends one.
 * 5. SIGNAL_NOCLDSTOP with neither 0 nor 1: InvalidArgument (-2).
 * 6. SIGKILL ends the stopped child: its end sends one, as always, and
 *    waitpid says SIGKILL ended it.
 *
 * Each check prints "chldstop: <n> passed (...)" or "chldstop: <n>
 * FAILED: why"; the last line is "chldstop: all passed" or "chldstop:
 * FAILED". Built for x86_64 and AArch64 (the call below is each one's).
 */
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

/* abi::call::SIGNAL_NOCLDSTOP. */
#define SIGNAL_NOCLDSTOP 98

static volatile sig_atomic_t chld;
static int failed;

static void on_chld(int signal) {
    (void)signal;
    chld++;
}

/* A system call with one argument: abi's convention (user/src/lib.rs). */
static long call1(long number, long a) {
    long result;
#if defined(__x86_64__)
    register long r10 __asm__("r10") = 0;
    __asm__ volatile("syscall" : "=a"(result) : "a"(number), "D"(a), "S"(0L), "d"(0L), "r"(r10) : "rcx", "r11", "memory");
#elif defined(__aarch64__)
    register long x8 __asm__("x8") = number;
    register long x0 __asm__("x0") = a;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8) : "memory");
    result = x0;
#else
#error "chldstop: no system call for this CPU"
#endif
    return result;
}

/* Waits up to `ms` for the count to reach `want`; the count then. */
static int count_by(int want, int ms) {
    for (int waited = 0; chld < want && waited < ms; waited += 10)
        usleep(10000);
    return chld;
}

static void report(int n, int ok, const char *what) {
    if (ok) {
        printf("chldstop: %d passed (%s)\n", n, what);
    } else {
        printf("chldstop: %d FAILED: %s (SIGCHLD count %d)\n", n, what, (int)chld);
        failed = 1;
    }
}

int main(void) {
    struct sigaction action = {0};
    action.sa_handler = on_chld;
    sigemptyset(&action.sa_mask);
    if (sigaction(SIGCHLD, &action, NULL) != 0) {
        printf("chldstop: FAILED: sigaction\n");
        return 1;
    }
    char *argv[] = {"forever", "spin", NULL};
    pid_t pid;
    if (posix_spawnp(&pid, "forever", NULL, NULL, argv, environ) != 0) {
        printf("chldstop: FAILED: forever could not be started\n");
        return 1;
    }
    usleep(200000); /* it runs */

    kill(pid, SIGSTOP);
    report(1, count_by(1, 3000) == 1, "a stop sent SIGCHLD");
    kill(pid, SIGCONT);
    report(2, count_by(2, 3000) == 2, "a continue sent SIGCHLD");

    long on = call1(SIGNAL_NOCLDSTOP, 1);
    kill(pid, SIGSTOP);
    usleep(500000);
    kill(pid, SIGCONT);
    usleep(500000);
    report(3, on == 0 && chld == 2, "with SIGNAL_NOCLDSTOP, a stop and a continue sent none");

    long off = call1(SIGNAL_NOCLDSTOP, 0);
    kill(pid, SIGSTOP);
    report(4, off == 0 && count_by(3, 3000) == 3, "SIGNAL_NOCLDSTOP off again: a stop sent SIGCHLD");

    report(5, call1(SIGNAL_NOCLDSTOP, 7) == -2, "SIGNAL_NOCLDSTOP 7 refused (InvalidArgument)");

    kill(pid, SIGKILL);
    int status = 0;
    pid_t ended = waitpid(pid, &status, 0);
    report(6, ended == pid && WIFSIGNALED(status) && WTERMSIG(status) == SIGKILL && count_by(4, 3000) == 4,
           "SIGKILL ended the stopped child, and its end sent SIGCHLD");

    printf("chldstop: %s\n", failed ? "FAILED" : "all passed");
    return failed;
}
