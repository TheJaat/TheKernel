/* wakestress.c - what ctest does with each test it runs, many times over
 * (wake-lost-1; TheJat-WSL's mailbox posts 37 and 38): a single-threaded
 * parent catches SIGCHLD with a handler that writes a byte to a pipe of
 * its own (libuv's signal pipe), starts a child whose standard output is
 * another pipe, and waits in poll() on the two until the child's output
 * has ended and the handler has told it - then waitpid(WNOHANG) must find
 * the child. Each child prints a line and ends at once, so its end, its
 * pipe's closing and its SIGCHLD come together while the parent sleeps
 * in poll, as ctest's did when it hung (about 1 child in 247).
 *
 *   wakestress N    N children, one after the other; a line every 250
 *                   ("wakestress: 250 children"), and at the end
 *                   "wakestress: N children, all reaped"
 *   wakestress child   what each child runs: one line, then exit
 *
 *   wakestress busy N   as `wakestress N`, but the parent works while
 *                   each child runs and ends - big blocks allocated and
 *                   freed, as cmake does with a ninja's output - so the
 *                   child's SIGCHLD comes while the parent is inside
 *                   malloc or free, not asleep in poll (cmake-hang-1).
 *                   The handler's write() once allocated: it waited for
 *                   the heap's lock its own thread held, for ever.
 *                   "wakestress: 250 busy children" ... and at the end
 *                   "wakestress: N busy children, all reaped"
 *
 *   wakestress watched N   a process that waits for N children, one after
 *                   the other, in a waitpid that sleeps, while this one
 *                   asks after it without pause (waitpid, WNOHANG): its
 *                   record is read all the time, by a thread the timer
 *                   switches out, as its children's ends signal it. An
 *                   end and its waiter once stood still for ever so, both
 *                   CPUs spinning (longnames64-test, night-b19).
 *                   "wakestress: 250 waited for" and, at the end,
 *                   "wakestress: N waited for, watched"
 *
 * A lost wake-up leaves the parent in poll for ever: no more lines.
 */
#include <errno.h>
#include <limits.h>
#include <poll.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static int signal_pipe[2];

static void on_child(int signal)
{
    char byte = (char)signal;
    int saved = errno;
    (void)!write(signal_pipe[1], &byte, 1);
    errno = saved;
}

/* `waiting`'s: told of each end, and that is all - nobody there reads the
 * signal pipe, which would fill and hold the handler in its write. */
static volatile sig_atomic_t told;

static void count_child(int signal)
{
    (void)signal;
    told++;
}

/* `busy`'s work while a child runs: blocks of 256 KiB - over the size
 * malloc keeps per thread, so each goes to the heap under its lock, and
 * its free gives pages back to the kernel (a system call, where a signal
 * is delivered) with that lock held. */
static void work(void)
{
    for (int k = 0; k < 64; k++) {
        volatile char *block = malloc(256 * 1024);
        if (block == NULL) {
            printf("wakestress: failed: malloc\n");
            exit(1);
        }
        block[0] = (char)k;
        block[256 * 1024 - 1] = (char)k;
        free((void *)block);
    }
}

static int one_child(int n, int busy)
{
    int out[2];
    if (pipe(out) != 0) {
        printf("wakestress: failed: pipe, child %d\n", n);
        return 1;
    }
    posix_spawn_file_actions_t actions;
    posix_spawn_file_actions_init(&actions);
    posix_spawn_file_actions_adddup2(&actions, out[1], 1);
    char *argv[] = {"wakestress", "child", NULL};
    pid_t child;
    int code = posix_spawnp(&child, "wakestress", &actions, NULL, argv, NULL);
    posix_spawn_file_actions_destroy(&actions);
    close(out[1]);
    if (code != 0) {
        printf("wakestress: failed: spawn %d, child %d\n", code, n);
        return 1;
    }
    int ended = 0, reaped = 0, missed = 0;
    char buffer[256];
    if (busy)
        work();
    while (!ended || !reaped) {
        struct pollfd fds[2] = {{signal_pipe[0], POLLIN, 0}, {out[0], POLLIN, 0}};
        /* libuv's "for ever": INT_MAX milliseconds, a deadline - as ctest. */
        /* A SIGCHLD whose WNOHANG found nothing (`missed`): looked at
         * again in two seconds, and said - mailbox 38's gap, told apart
         * from 37's, where nothing at all comes. */
        int ready = poll(fds, ended ? 1 : 2, missed ? 2000 : INT_MAX);
        if (ready == 0 && missed) {
            printf("wakestress: SIGCHLD came but waitpid(WNOHANG) found no child (the gap of mailbox 38), child %d\n", n);
            if (waitpid(child, NULL, WNOHANG) == child)
                reaped = 1;
            continue;
        }
        if (ready < 0) {
            if (errno == EINTR)
                continue;
            printf("wakestress: failed: poll errno %d, child %d\n", errno, n);
            return 1;
        }
        if (!ended && (fds[1].revents & (POLLIN | POLLHUP))) {
            ssize_t got = read(out[0], buffer, sizeof buffer);
            if (got <= 0)
                ended = 1;
        }
        if (fds[0].revents & POLLIN) {
            (void)!read(signal_pipe[0], buffer, sizeof buffer);
            int status;
            pid_t found = waitpid(child, &status, WNOHANG);
            if (found == child)
                reaped = 1;
            else if (found != 0) {
                printf("wakestress: failed: waitpid %d errno %d, child %d\n", (int)found, errno, n);
                return 1;
            }
            else
                missed = 1; /* the SIGCHLD came, the child not there to reap */
        }
    }
    close(out[0]);
    return 0;
}

static pid_t start(char *what, char *count)
{
    char *argv[] = {"wakestress", what, count, NULL};
    pid_t child;
    return posix_spawnp(&child, "wakestress", NULL, NULL, argv, NULL) == 0 ? child : -1;
}

/* `watched`'s other half: the children waited for. */
static int wait_for_each(int count)
{
    for (int n = 1; n <= count; n++) {
        int status;
        pid_t child = start("quiet", NULL), found;
        if (child < 0) {
            printf("wakestress: failed: spawn, waited child %d\n", n);
            return 1;
        }
        do
            found = waitpid(child, &status, 0);
        while (found < 0 && errno == EINTR);
        if (found != child || status != 0) {
            printf("wakestress: failed: waitpid %d status %d, waited child %d\n", (int)found, status, n);
            return 1;
        }
        if (n % 250 == 0)
            printf("wakestress: %d waited for\n", n);
    }
    return 0;
}

static int watch(char *count)
{
    int status;
    pid_t waiting = start("waiting", count), found;
    if (waiting < 0) {
        printf("wakestress: failed: spawn of the waiting one\n");
        return 1;
    }
    while ((found = waitpid(waiting, &status, WNOHANG)) == 0 || (found < 0 && errno == EINTR))
        ;
    if (found != waiting || status != 0) {
        printf("wakestress: failed: the waiting one: waitpid %d status %d\n", (int)found, status);
        return 1;
    }
    printf("wakestress: %s waited for, watched\n", count);
    return 0;
}

int main(int argc, char **argv)
{
    if (argc > 1 && strcmp(argv[1], "quiet") == 0)
        return 0;
    if (argc > 2 && strcmp(argv[1], "watched") == 0)
        return watch(argv[2]);
    if (argc > 1 && strcmp(argv[1], "child") == 0) {
        printf("child here\n");
        return 0;
    }
    int count = argc > 1 ? atoi(argv[1]) : 1000;
    if (pipe(signal_pipe) != 0) {
        printf("wakestress: failed: the signal pipe\n");
        return 1;
    }
    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = on_child;
    sigemptyset(&action.sa_mask);
    sigaction(SIGCHLD, &action, NULL);
    if (argc > 2 && strcmp(argv[1], "waiting") == 0) {
        action.sa_handler = count_child;
        sigaction(SIGCHLD, &action, NULL);
        return wait_for_each(atoi(argv[2]));
    }
    int busy = argc > 2 && strcmp(argv[1], "busy") == 0;
    if (busy)
        count = atoi(argv[2]);
    const char *kind = busy ? " busy" : "";
    for (int n = 1; n <= count; n++) {
        if (one_child(n, busy) != 0)
            return 1;
        if (n % 250 == 0)
            printf("wakestress: %d%s children\n", n, kind);
    }
    printf("wakestress: %d%s children, all reaped\n", count, kind);
    return 0;
}
