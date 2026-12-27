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
 *   wakestress handlers N   N children, a SIGCHLD handler that does
 *                   what a shell's or libuv's does and more (signal-safe-1):
 *                   it reaps with waitpid(WNOHANG), writes a byte to a
 *                   blocking pipe, mallocs and frees, reads a pipe it
 *                   has never read before, sets a timer again - while
 *                   the parent spawns, mallocs and frees, reads its
 *                   child's pipe, reaps with waitpid and sets the timer,
 *                   all the time. A handler that met a lock its own
 *                   thread held - spawn's lists of children, the heap's,
 *                   malloc's, the timers' - waited for ever.
 *                   "wakestress: 250 handled children" ... and at the end
 *                   "wakestress: N handled children, all reaped"
 *
 *   wakestress altstack N   N children, the SIGCHLD handler on a signal
 *                   stack of MINSIGSTKSZ (4 KiB) bytes, writing to a pipe
 *                   one byte, 2000 bytes (one message, whole) and 20000
 *                   (more than one): a write once kept 16 KiB on the
 *                   stack and ran far past its end. The memory below
 *                   the signal stack is checked after each child. (A
 *                   signal deferred - it came inside malloc, say - runs
 *                   its handler as that part ends, off the signal stack:
 *                   counted, not checked.)
 *                   "wakestress: altstack: deepest D of 4096 bytes; ..." and
 *                   "wakestress: N altstack children, all reaped"
 *
 *   wakestress deferred N   N signals from a timer, each while this
 *                   program does nothing but malloc and free - no read,
 *                   no write, nothing that ends another part where no
 *                   handler runs: a signal that lands inside malloc is
 *                   deferred, and must be delivered as malloc's part ends,
 *                   not whenever something else happens to look. The
 *                   handler mallocs too, and fills its blocks: one
 *                   handed out twice changes the program's.
 *                   "wakestress: N deferred signals, all delivered"
 *   wakestress forward N    N times: a program whose standard input is
 *                   a pipe reads 1 byte of a longer message (the rest
 *                   held in it), then starts a child on the same
 *                   standard input - which libc feeds with a thread of
 *                   its own (spawn.rs's `forwarded`, a thread of the
 *                   taaj crate's, not a pthread) that allocates as it
 *                   starts. The child must read every byte after the
 *                   first, in order.
 *                   "wakestress: N forwarded, all read"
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
#include <time.h>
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

/* `handlers`' and `altstack`'s: children reaped in the handler, and in
 * the parent. */
static volatile sig_atomic_t reaped_by_handler;
static int reaped_by_parent;
/* How many times the handler has run: once for each child, whoever reaps
 * it - a signal deferred while the parent was where no handler may run
 * (inside malloc, say) must still be delivered as that part ends. */
static volatile sig_atomic_t handler_runs;

/* `handlers`: pipes the handler writes a byte to and reads it back from,
 * each new to it - the parent makes the next before each child (`hand`
 * says which of the two is current, and only the other is ever
 * closed). The handler runs on the parent's thread, between two of its
 * instructions, so it always sees one of them open. */
static int hand[2][2];
static volatile sig_atomic_t hand_now;
static volatile sig_atomic_t hand_bad;
static timer_t timer;

static void handler_reaps(int signal)
{
    int saved = errno;
    handler_runs++;
    int status;
    while (waitpid(-1, &status, WNOHANG) > 0)
        reaped_by_handler++;
    char byte = (char)signal;
    (void)!write(signal_pipe[1], &byte, 1);
    /* Not async-signal-safe by POSIX, but common: malloc in a handler. */
    for (int k = 0; k < 4; k++) {
        char *block = malloc(k == 3 ? 100000 : 24 + 300 * k);
        if (block != NULL)
            block[0] = 1;
        free(block);
    }
    int now = hand_now;
    char back = 0;
    if (write(hand[now][1], "h", 1) != 1 || read(hand[now][0], &back, 1) != 1 || back != 'h')
        hand_bad = 1;
    struct itimerspec far = {{0, 0}, {3600, 0}};
    (void)timer_settime(timer, 0, &far, NULL);
    errno = saved;
}

/* The parent's work while a child runs: small blocks (the thread's cache
 * and the pieces), big ones (the heap, under its lock, each free a system
 * call there), the timer and waitpid - each a lock the handler needs. */
static void handled_work(int n)
{
    for (int k = 0; k < 64; k++) {
        size_t size = (k % 4 == 3) ? 256 * 1024 : (size_t)(16 + (n * 7 + k * 131) % 4000);
        volatile char *block = malloc(size);
        if (block == NULL) {
            printf("wakestress: failed: malloc\n");
            exit(1);
        }
        block[0] = (char)k;
        block[size - 1] = (char)k;
        free((void *)block);
        if (k % 8 == 0) {
            struct itimerspec far = {{0, 0}, {3600, 0}};
            (void)timer_settime(timer, 0, &far, NULL);
            int status;
            while (waitpid(-1, &status, WNOHANG) > 0)
                reaped_by_parent++;
        }
    }
}

/* One child of `handlers` or `altstack`: started with its output on a
 * pipe, which is read to its end while `work` runs between reads; then
 * waited for until the handler or the parent has reaped it. */
static int handled_child(int n, void (*work)(int), void (*drain)(void))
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
    char buffer[256];
    for (;;) {
        work(n);
        ssize_t got = read(out[0], buffer, sizeof buffer);
        if (got == 0)
            break;
        if (got < 0 && errno != EINTR) {
            printf("wakestress: failed: read errno %d, child %d\n", errno, n);
            return 1;
        }
    }
    close(out[0]);
    /* Reaped by one or the other by now, or soon, and its SIGCHLD's
     * handler run: the signal may still be on its way. The signal pipe
     * drained as it waits. */
    for (int tries = 0; reaped_by_handler + reaped_by_parent < n || handler_runs < n; tries++) {
        struct pollfd fds[1] = {{signal_pipe[0], POLLIN, 0}};
        if (poll(fds, 1, 100) > 0)
            (void)!read(signal_pipe[0], buffer, sizeof buffer);
        work(n);
        if (drain != NULL)
            drain();
        if (tries == 300) {
            printf("wakestress: failed: child %d never reaped, or its SIGCHLD lost (%d by the handler, %d by the parent, "
                   "%d handlers run)\n", n, (int)reaped_by_handler, reaped_by_parent, (int)handler_runs);
            return 1;
        }
    }
    struct pollfd fds[1] = {{signal_pipe[0], POLLIN, 0}};
    while (poll(fds, 1, 0) > 0)
        (void)!read(signal_pipe[0], buffer, sizeof buffer);
    return 0;
}

static int handlers(int count)
{
    struct sigevent event;
    memset(&event, 0, sizeof event);
    event.sigev_notify = SIGEV_SIGNAL;
    event.sigev_signo = SIGUSR2;
    signal(SIGUSR2, SIG_IGN);
    if (timer_create(CLOCK_MONOTONIC, &event, &timer) != 0) {
        printf("wakestress: failed: timer_create errno %d\n", errno);
        return 1;
    }
    if (pipe(hand[0]) != 0) {
        printf("wakestress: failed: the handler's pipe\n");
        return 1;
    }
    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = handler_reaps;
    action.sa_flags = SA_RESTART;
    sigemptyset(&action.sa_mask);
    sigaction(SIGCHLD, &action, NULL);
    for (int n = 1; n <= count; n++) {
        /* A pipe the handler has never read: the other place, made new. */
        int next = 1 - hand_now;
        if (n > 1) {
            close(hand[next][0]);
            close(hand[next][1]);
        }
        if (pipe(hand[next]) != 0) {
            printf("wakestress: failed: the handler's pipe, child %d\n", n);
            return 1;
        }
        hand_now = next;
        if (handled_child(n, handled_work, NULL) != 0)
            return 1;
        if (hand_bad) {
            printf("wakestress: failed: the handler's pipe did not give its byte back, child %d\n", n);
            return 1;
        }
        if (n % 250 == 0)
            printf("wakestress: %d handled children\n", n);
    }
    printf("wakestress: %d handled children, all reaped (%d by the handler)\n", count, (int)reaped_by_handler);
    return 0;
}

/* `altstack`: the signal stack, MINSIGSTKSZ bytes in the middle of an
 * area whose rest is a known pattern - what is below it is where a
 * handler that runs past its end writes. */
#define BELOW (32 * 1024)
static unsigned char area[BELOW + MINSIGSTKSZ + 4096];
static int out_pipe[2];
/* Handlers run on the signal stack, and off it: one deferred - the
 * signal came while the parent was where no handler may run, inside
 * malloc say - runs as that part ends, on the stack it is on (signal.c's
 * `__taaj_signal_run_waiting`). */
static volatile sig_atomic_t on_signal_stack, off_signal_stack;
static volatile long written_by_handler;
static long read_back;
/* Each handler's writes: 1 + 2000 + 20000 bytes. */
#define HANDLER_BYTES 22001

static void handler_writes(int signal)
{
    int saved = errno;
    char here;
    if (&here < (char *)&area[BELOW] || &here >= (char *)&area[BELOW + MINSIGSTKSZ])
        off_signal_stack++;
    else
        on_signal_stack++;
    handler_runs++;
    int status;
    while (waitpid(-1, &status, WNOHANG) > 0)
        reaped_by_handler++;
    static char bytes[20000];
    static const size_t sizes[] = {1, 2000, 20000};
    for (int k = 0; k < 3; k++) {
        memset(bytes, 'a' + k, sizes[k]);
        ssize_t went = write(out_pipe[1], bytes, sizes[k]);
        if (went > 0)
            written_by_handler += went;
    }
    char byte = (char)signal;
    (void)!write(signal_pipe[1], &byte, 1);
    errno = saved;
}

static void altstack_work(int n)
{
    (void)n;
    int status;
    while (waitpid(-1, &status, WNOHANG) > 0)
        reaped_by_parent++;
}

/* What the handler wrote, read as it comes: the pipe holds 64 KiB, and
 * each handler writes 22001 bytes. */
static void altstack_drain(void)
{
    static char buffer[16384];
    for (;;) {
        struct pollfd fds[1] = {{out_pipe[0], POLLIN, 0}};
        if (poll(fds, 1, 0) <= 0)
            return;
        ssize_t got = read(out_pipe[0], buffer, sizeof buffer);
        if (got <= 0)
            return;
        read_back += got;
    }
}

static void altstack_work_and_drain(int n)
{
    altstack_work(n);
    altstack_drain();
}

static int altstack(int count)
{
    memset(area, 0xa5, sizeof area);
    stack_t stack = {.ss_sp = &area[BELOW], .ss_flags = 0, .ss_size = MINSIGSTKSZ};
    if (sigaltstack(&stack, NULL) != 0) {
        printf("wakestress: failed: sigaltstack errno %d\n", errno);
        return 1;
    }
    if (pipe(out_pipe) != 0) {
        printf("wakestress: failed: the handler's pipe\n");
        return 1;
    }
    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = handler_writes;
    action.sa_flags = SA_ONSTACK | SA_RESTART;
    sigemptyset(&action.sa_mask);
    sigaction(SIGCHLD, &action, NULL);
    for (int n = 1; n <= count; n++) {
        if (handled_child(n, altstack_work_and_drain, altstack_drain) != 0)
            return 1;
        for (size_t i = 0; i < BELOW; i++)
            if (area[i] != 0xa5) {
                printf("wakestress: failed: the handler ran %d bytes past the end of its signal stack, child %d\n",
                       (int)(BELOW - i), n);
                return 1;
            }
        if (n % 250 == 0)
            printf("wakestress: %d altstack children\n", n);
    }
    for (int tries = 0; read_back < written_by_handler && tries < 100; tries++) {
        altstack_drain();
        struct timespec tick = {0, 10000000};
        nanosleep(&tick, NULL);
    }
    size_t deepest = 0;
    for (size_t i = BELOW; i < BELOW + MINSIGSTKSZ; i++)
        if (area[i] != 0xa5) {
            deepest = BELOW + MINSIGSTKSZ - i;
            break;
        }
    printf("wakestress: altstack: deepest %d of %d bytes; %d handlers on the signal stack, %d deferred off it\n",
           (int)deepest, MINSIGSTKSZ, (int)on_signal_stack, (int)off_signal_stack);
    if (on_signal_stack == 0) {
        printf("wakestress: failed: no handler ran on its signal stack\n");
        return 1;
    }
    if (written_by_handler != (long)handler_runs * HANDLER_BYTES || read_back != written_by_handler) {
        printf("wakestress: failed: %d handlers wrote %ld bytes, %ld read\n", (int)handler_runs, written_by_handler, read_back);
        return 1;
    }
    printf("wakestress: %d altstack children, all reaped (%ld bytes written by the handler)\n", count, written_by_handler);
    return 0;
}

/* `deferred`: the handler's mark, and the work while it is awaited. */
static volatile sig_atomic_t alarmed;

static void on_alarm(int signal)
{
    (void)signal;
    /* malloc in the handler too (common, if not async-signal-safe):
     * blocks of the classes the program's loop uses, filled whole - one
     * handed to both, or a cache spoiled, shows in the loop's check. */
    for (int i = 0; i < 4; i++) {
        size_t size = 16 + (size_t)(alarmed * 131 + i * 509) % 2000;
        unsigned char *block = malloc(size);
        if (block != NULL)
            memset(block, 0xee, size);
        free(block);
    }
    alarmed++;
}

static long nanoseconds_now(void)
{
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return now.tv_sec * 1000000000L + now.tv_nsec;
}

static int deferred(int count)
{
    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = on_alarm;
    action.sa_flags = SA_RESTART;
    sigemptyset(&action.sa_mask);
    sigaction(SIGALRM, &action, NULL);
    struct sigevent event;
    memset(&event, 0, sizeof event);
    event.sigev_notify = SIGEV_SIGNAL;
    event.sigev_signo = SIGALRM;
    timer_t alarm_timer;
    if (timer_create(CLOCK_MONOTONIC, &event, &alarm_timer) != 0) {
        printf("wakestress: failed: timer_create errno %d\n", errno);
        return 1;
    }
    static unsigned char *blocks[64];
    static size_t sizes[64];
    for (int n = 1; n <= count; n++) {
        int before = alarmed;
        /* 0.2 to 1.7 ms: lands anywhere in the loop below. */
        struct itimerspec soon = {{0, 0}, {0, 200000 + (n * 7919) % 1500000}};
        timer_settime(alarm_timer, 0, &soon, NULL);
        long give_up = nanoseconds_now() + 3000000000L;
        unsigned k = 0;
        while (alarmed == before) {
            /* Small blocks (the cache, the pieces) and, now and then, a
             * big one (the heap's lock): nothing else. */
            for (int i = 0; i < 64; i++) {
                size_t size = (k++ % 16 == 0) ? 70000 : 16 + (k * 37) % 2000;
                if (blocks[i] != NULL && (blocks[i][0] != (unsigned char)i || blocks[i][sizes[i] - 1] != (unsigned char)i)) {
                    printf("wakestress: failed: a block of malloc's changed under the program (signal %d)\n", n);
                    return 1;
                }
                free(blocks[i]);
                blocks[i] = malloc(size);
                if (blocks[i] == NULL) {
                    printf("wakestress: failed: malloc\n");
                    return 1;
                }
                sizes[i] = size;
                blocks[i][0] = (unsigned char)i;
                blocks[i][size - 1] = (unsigned char)i;
            }
            if (nanoseconds_now() > give_up) {
                printf("wakestress: failed: signal %d, deferred inside malloc, was never delivered\n", n);
                return 1;
            }
        }
        if (n % 250 == 0)
            printf("wakestress: %d deferred signals\n", n);
    }
    printf("wakestress: %d deferred signals, all delivered\n", count);
    return 0;
}

/* `forward`: the stream's byte at `at`, and its length. */
#define FORWARD_FIRST 4000
#define FORWARD_TOTAL (FORWARD_FIRST + 30000)

static unsigned char forward_byte(long at)
{
    return (unsigned char)(at * 7 + 3);
}

static int forward_child(void)
{
    static unsigned char buffer[4096];
    long at = 1;
    for (;;) {
        ssize_t n = read(0, buffer, sizeof buffer);
        if (n < 0 && errno == EINTR)
            continue;
        if (n <= 0)
            break;
        for (ssize_t i = 0; i < n; i++, at++) {
            if (buffer[i] != forward_byte(at)) {
                printf("wakestress: failed: forwarded byte %ld wrong\n", at);
                return 1;
            }
        }
    }
    if (at != FORWARD_TOTAL) {
        printf("wakestress: failed: the child read %ld bytes of %d\n", at - 1, FORWARD_TOTAL - 1);
        return 1;
    }
    return 0;
}

/* The middle program: its standard input is the pipe; one byte read
 * (taaj::Input takes the whole message and holds the rest), then a
 * child started on the same standard input - libc hands it the bytes
 * held and the rest through a thread of its own. Its exit is the
 * child's. */
static int forward_middle(void)
{
    unsigned char first;
    if (read(0, &first, 1) != 1 || first != forward_byte(0)) {
        printf("wakestress: failed: the middle's first byte\n");
        return 1;
    }
    char *argv[] = {"wakestress", "forward-child", NULL};
    pid_t child;
    int code = posix_spawnp(&child, "wakestress", NULL, NULL, argv, NULL);
    if (code != 0) {
        printf("wakestress: failed: the middle's posix_spawnp %d\n", code);
        return 1;
    }
    int status;
    if (waitpid(child, &status, 0) != child || !WIFEXITED(status))
        return 1;
    return WEXITSTATUS(status);
}

static int forward(int count)
{
    static unsigned char stream[FORWARD_TOTAL];
    for (long at = 0; at < FORWARD_TOTAL; at++)
        stream[at] = forward_byte(at);
    for (int n = 1; n <= count; n++) {
        int out[2];
        if (pipe(out) != 0) {
            printf("wakestress: failed: pipe errno %d\n", errno);
            return 1;
        }
        posix_spawn_file_actions_t actions;
        posix_spawn_file_actions_init(&actions);
        posix_spawn_file_actions_adddup2(&actions, out[0], 0);
        posix_spawn_file_actions_addclose(&actions, out[1]);
        char *argv[] = {"wakestress", "forward-middle", NULL};
        pid_t middle;
        int code = posix_spawnp(&middle, "wakestress", &actions, NULL, argv, NULL);
        posix_spawn_file_actions_destroy(&actions);
        close(out[0]);
        if (code != 0) {
            printf("wakestress: failed: posix_spawnp %d, round %d\n", code, n);
            return 1;
        }
        /* One message of FORWARD_FIRST bytes the middle reads 1 of, then
         * the rest in pieces. */
        for (long at = 0; at < FORWARD_TOTAL;) {
            long piece = at == 0 ? FORWARD_FIRST : (FORWARD_TOTAL - at < 3000 ? FORWARD_TOTAL - at : 3000);
            ssize_t went = write(out[1], stream + at, (size_t)piece);
            if (went <= 0) {
                printf("wakestress: failed: write errno %d, round %d\n", errno, n);
                return 1;
            }
            at += went;
        }
        close(out[1]);
        int status;
        if (waitpid(middle, &status, 0) != middle || !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
            printf("wakestress: failed: the forwarded child, round %d (status %#x)\n", n, status);
            return 1;
        }
    }
    printf("wakestress: %d forwarded, all read\n", count);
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
    if (argc > 1 && strcmp(argv[1], "forward-child") == 0)
        return forward_child();
    if (argc > 1 && strcmp(argv[1], "forward-middle") == 0)
        return forward_middle();
    if (argc > 2 && strcmp(argv[1], "forward") == 0)
        return forward(atoi(argv[2]));
    int count = argc > 1 ? atoi(argv[1]) : 1000;
    if (pipe(signal_pipe) != 0) {
        printf("wakestress: failed: the signal pipe\n");
        return 1;
    }
    if (argc > 2 && strcmp(argv[1], "handlers") == 0)
        return handlers(atoi(argv[2]));
    if (argc > 2 && strcmp(argv[1], "altstack") == 0)
        return altstack(atoi(argv[2]));
    if (argc > 2 && strcmp(argv[1], "deferred") == 0)
        return deferred(atoi(argv[2]));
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
