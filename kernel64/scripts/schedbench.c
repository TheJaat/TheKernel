/* schedbench.c - the threads and scheduling benchmark (MaK-WSL/sched's K67
 * and K95, journal entry 116). It measures; it does not judge: every line
 * is a number for the journal, and the next scheduling item is measured
 * against it, on the same machine, before and after.
 *
 *   schedbench all CPUS      every measurement below; CPUS is how many CPUs
 *                            the machine was booted with (TheTaaJ's sysconf
 *                            does not know), only printed with the results
 *   schedbench exit          returns at once: what "spawn" starts
 *   schedbench busy FROM TO [NICE]
 *                            waits until FROM, spins until TO (both in
 *                            nanoseconds of the monotonic clock), then
 *                            prints the CPU time it got in between: what
 *                            "fair" starts four of; at nice NICE if given
 *
 * The measurements, each printed as "schedbench: NAME VALUE UNIT ...":
 *
 *   yield     two threads taking turns with sched_yield: the cost of a
 *             switch between two threads of one process (on one CPU each
 *             yield is a switch; on more, a yield may find nobody waiting)
 *   handoff   two threads passing a turn back and forth through a mutex
 *             and a condition: a wake-up through the kernel's futexes, and
 *             the woken thread's way back to a CPU - one way, in ns
 *   create    pthread_create and pthread_join of a thread that returns
 *   spawn     posix_spawn of a program that exits at once, and waitpid
 *   wake      wake-to-run latency: the time from pthread_cond_signal to
 *             the woken thread running, median, 99th centile and worst
 *   scale     a fixed amount of arithmetic shared among 1, 2, 4 and 8
 *             threads: the time each took, and the speed-up over one
 *   fair      four busy programs over the same two seconds: the CPU time
 *             each got (they print it themselves: "schedbench: busy ...
 *             cpu"). The window is the same for all four - they are started
 *             one after another, and a window from each one's own start
 *             would give the first more time alone
 *
 * And since K20 (priorities and affinity, journal entry 124):
 *
 *   nice      as fair, two of the four at nice 10: on one or two CPUs the
 *             two at nice 0 get the CPUs and the two at 10 next to nothing
 *             (priorities are strict)
 *   pinned    two busy threads for one second, pinned to CPU 0, then the
 *             same two free: pinned, they share one CPU
 *   loaded    wake-to-run latency with every CPU busy, the busy programs
 *             at nice 0 (the woken thread waits its turn) and at nice 10
 *             (it takes a CPU at once)
 *
 * The clock is CLOCK_MONOTONIC (the CPU's counter, to the nanosecond);
 * CPU time is CLOCK_PROCESS_CPUTIME_ID (journal entry 114). */

#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <sys/resource.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

extern char **environ;

static long long now_ns(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (long long)t.tv_sec * 1000000000LL + t.tv_nsec;
}

static long long cpu_ns(void)
{
    struct timespec t;
    clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &t);
    return (long long)t.tv_sec * 1000000000LL + t.tv_nsec;
}

/* ---- yield: two threads taking turns ---------------------------------- */

#define YIELDS 20000
static volatile int yield_go;

static void *yielder(void *unused)
{
    (void)unused;
    while (!yield_go)
        sched_yield();
    for (int i = 0; i < YIELDS; i++)
        sched_yield();
    return NULL;
}

static void bench_yield(void)
{
    pthread_t other;
    yield_go = 0;
    pthread_create(&other, NULL, yielder, NULL);
    long long start = now_ns();
    yield_go = 1;
    for (int i = 0; i < YIELDS; i++)
        sched_yield();
    pthread_join(other, NULL);
    long long took = now_ns() - start;
    printf("schedbench: yield %lld ns each (2 threads, %d yields each)\n", took / (2LL * YIELDS), YIELDS);
}

/* ---- handoff: a turn passed through a mutex and a condition ----------- */

#define HANDOFFS 2000
static pthread_mutex_t turn_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t turn_changed = PTHREAD_COND_INITIALIZER;
static int turn; /* 0: main's turn, 1: the other's */

static void *handoff_partner(void *unused)
{
    (void)unused;
    for (int i = 0; i < HANDOFFS; i++) {
        pthread_mutex_lock(&turn_lock);
        while (turn != 1)
            pthread_cond_wait(&turn_changed, &turn_lock);
        turn = 0;
        pthread_cond_signal(&turn_changed);
        pthread_mutex_unlock(&turn_lock);
    }
    return NULL;
}

static void bench_handoff(void)
{
    pthread_t other;
    turn = 0;
    pthread_create(&other, NULL, handoff_partner, NULL);
    long long start = now_ns();
    for (int i = 0; i < HANDOFFS; i++) {
        pthread_mutex_lock(&turn_lock);
        turn = 1;
        pthread_cond_signal(&turn_changed);
        while (turn != 0)
            pthread_cond_wait(&turn_changed, &turn_lock);
        pthread_mutex_unlock(&turn_lock);
    }
    long long took = now_ns() - start;
    pthread_join(other, NULL);
    printf("schedbench: handoff %lld ns one way (%d round trips)\n", took / (2LL * HANDOFFS), HANDOFFS);
}

/* ---- create: a thread made and joined ---------------------------------- */

#define CREATES 200

static void *returns(void *unused)
{
    return unused;
}

static void bench_create(void)
{
    long long start = now_ns();
    for (int i = 0; i < CREATES; i++) {
        pthread_t t;
        if (pthread_create(&t, NULL, returns, NULL) != 0) {
            printf("schedbench: create failed at %d: errno %d\n", i, errno);
            return;
        }
        pthread_join(t, NULL);
    }
    long long took = now_ns() - start;
    printf("schedbench: create %lld us each (%d threads, made and joined)\n", took / CREATES / 1000, CREATES);
}

/* ---- spawn: a program started and waited for --------------------------- */

#define SPAWNS 20

static pid_t start(char *const argv[])
{
    pid_t pid = -1;
    if (posix_spawnp(&pid, "schedbench", NULL, NULL, argv, environ) != 0)
        return -1;
    return pid;
}

static void bench_spawn(void)
{
    char *argv[] = {"schedbench", "exit", NULL};
    long long start_ns = now_ns();
    for (int i = 0; i < SPAWNS; i++) {
        int status;
        pid_t pid = start(argv);
        if (pid < 0 || waitpid(pid, &status, 0) != pid) {
            printf("schedbench: spawn failed at %d\n", i);
            return;
        }
    }
    long long took = now_ns() - start_ns;
    printf("schedbench: spawn %lld us each (%d programs, started and waited for)\n", took / SPAWNS / 1000, SPAWNS);
}

/* ---- wake: from the signal to the woken thread running ----------------- */

#define WAKES 200
static pthread_mutex_t wake_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t wake_up = PTHREAD_COND_INITIALIZER;
static pthread_cond_t woken = PTHREAD_COND_INITIALIZER;
static long long signalled_at, ran_at;
static int wake_round, wake_seen;

static void *sleeper_n(void *rounds)
{
    for (int round = 1; round <= (int)(long)rounds; round++) {
        pthread_mutex_lock(&wake_lock);
        while (wake_round < round)
            pthread_cond_wait(&wake_up, &wake_lock);
        ran_at = now_ns();
        wake_seen = round;
        pthread_cond_signal(&woken);
        pthread_mutex_unlock(&wake_lock);
    }
    return NULL;
}

static int by_value(const void *a, const void *b)
{
    long long x = *(const long long *)a, y = *(const long long *)b;
    return (x > y) - (x < y);
}

static void bench_wake(void)
{
    static long long samples[WAKES];
    pthread_t other;
    wake_round = wake_seen = 0;
    pthread_create(&other, NULL, sleeper_n, (void *)(long)WAKES);
    for (int round = 1; round <= WAKES; round++) {
        /* Long enough for the sleeper to be asleep again, off its CPU. */
        struct timespec gap = {0, 2000000};
        nanosleep(&gap, NULL);
        pthread_mutex_lock(&wake_lock);
        wake_round = round;
        signalled_at = now_ns();
        pthread_cond_signal(&wake_up);
        while (wake_seen < round)
            pthread_cond_wait(&woken, &wake_lock);
        samples[round - 1] = ran_at - signalled_at;
        pthread_mutex_unlock(&wake_lock);
    }
    pthread_join(other, NULL);
    qsort(samples, WAKES, sizeof samples[0], by_value);
    printf("schedbench: wake median %lld us, 99%% %lld us, worst %lld us (%d wake-ups)\n", samples[WAKES / 2] / 1000,
           samples[WAKES * 99 / 100] / 1000, samples[WAKES - 1] / 1000, WAKES);
}

/* ---- scale: the same arithmetic on 1, 2, 4 and 8 threads --------------- */

#define WORK 400000000ULL /* multiply-adds in all */

struct share {
    unsigned long long count;
    unsigned long long result;
};

static void *crunch(void *arg)
{
    struct share *s = arg;
    unsigned long long x = 1;
    for (unsigned long long i = 0; i < s->count; i++)
        x = x * 6364136223846793005ULL + 1442695040888963407ULL;
    s->result = x;
    return NULL;
}

static long long run_shared(int threads)
{
    pthread_t t[8];
    struct share shares[8];
    long long start = now_ns();
    for (int i = 0; i < threads; i++) {
        shares[i].count = WORK / threads;
        pthread_create(&t[i], NULL, crunch, &shares[i]);
    }
    for (int i = 0; i < threads; i++)
        pthread_join(t[i], NULL);
    return now_ns() - start;
}

static void bench_scale(void)
{
    long long one = run_shared(1);
    printf("schedbench: scale 1 thread %lld ms\n", one / 1000000);
    for (int threads = 2; threads <= 8; threads *= 2) {
        long long took = run_shared(threads);
        printf("schedbench: scale %d threads %lld ms, %lld.%02lld times one\n", threads, took / 1000000, one / took,
               (one * 100 / took) % 100);
    }
}

/* ---- fair: four busy programs, the CPU time each got ------------------- */

static void bench_fair(void)
{
    char from[24], to[24];
    long long begin = now_ns() + 300000000LL; /* time for all four to start */
    snprintf(from, sizeof from, "%lld", begin);
    snprintf(to, sizeof to, "%lld", begin + 2000000000LL);
    char *argv[] = {"schedbench", "busy", from, to, NULL};
    pid_t pids[4];
    for (int i = 0; i < 4; i++)
        pids[i] = start(argv);
    for (int i = 0; i < 4; i++) {
        int status;
        if (pids[i] > 0)
            waitpid(pids[i], &status, 0);
    }
    printf("schedbench: fair done (4 programs over the same 2 s; their lines say what each got)\n");
}

/* ---- K20: nice, pinned, loaded ------------------------------------------ */

/* Starts `count` busy programs over [from, to], the first `at_nice` of
 * them at nice `level`; returns how many started. */
static int start_busy(pid_t *pids, int count, long long from, long long to, int at_nice, int level)
{
    char a[24], b[24], n[8];
    snprintf(a, sizeof a, "%lld", from);
    snprintf(b, sizeof b, "%lld", to);
    snprintf(n, sizeof n, "%d", level);
    int started = 0;
    for (int i = 0; i < count; i++) {
        char *with_nice[] = {"schedbench", "busy", a, b, n, NULL};
        char *without[] = {"schedbench", "busy", a, b, NULL};
        pids[i] = start(i < at_nice ? with_nice : without);
        started += pids[i] > 0;
    }
    return started;
}

static void wait_all(pid_t *pids, int count)
{
    for (int i = 0; i < count; i++) {
        int status;
        if (pids[i] > 0)
            waitpid(pids[i], &status, 0);
    }
}

static void bench_nice(void)
{
    pid_t pids[4];
    long long begin = now_ns() + 300000000LL;
    start_busy(pids, 4, begin, begin + 2000000000LL, 2, 10);
    wait_all(pids, 4);
    printf("schedbench: nice done (4 programs over the same 2 s, two at nice 10)\n");
}

struct spinner {
    long long until;
    int pinned;
};

static void *spin_thread(void *arg)
{
    struct spinner *s = arg;
    if (s->pinned) {
        cpu_set_t one;
        CPU_ZERO(&one);
        CPU_SET(0, &one);
        pthread_setaffinity_np(pthread_self(), sizeof one, &one);
    }
    volatile unsigned long spins = 0;
    while (now_ns() < s->until)
        spins++;
    return NULL;
}

/* Two threads spinning for a second; the process's CPU time in that
 * second, in ms. */
static long long spin_pair(int pinned)
{
    pthread_t t[2];
    struct spinner s = {now_ns() + 1000000000LL, pinned};
    long long cpu0 = cpu_ns();
    for (int i = 0; i < 2; i++)
        pthread_create(&t[i], NULL, spin_thread, &s);
    for (int i = 0; i < 2; i++)
        pthread_join(t[i], NULL);
    return (cpu_ns() - cpu0) / 1000000;
}

/* A child takes its parent's nice (K190, journal entry 130): at nice 7,
 * this program starts one that says its priority in its exit code. */
static void bench_inherit(void)
{
    char *argv[] = {"schedbench", "priority", NULL};
    setpriority(PRIO_PROCESS, 0, 7);
    int status = 0;
    pid_t pid = start(argv);
    int ok = pid > 0 && waitpid(pid, &status, 0) == pid && WIFEXITED(status);
    setpriority(PRIO_PROCESS, 0, 0);
    if (ok)
        printf("schedbench: inherit: a child of a program at nice 7 runs at nice %d\n", WEXITSTATUS(status));
    else
        printf("schedbench: inherit failed\n");
}

static void bench_pinned(int cpus)
{
    if (cpus < 2) {
        printf("schedbench: pinned skipped (one CPU)\n");
        return;
    }
    long long pinned = spin_pair(1), free = spin_pair(0);
    printf("schedbench: pinned 2 threads to CPU 0: %lld ms cpu in 1000 ms; free: %lld ms cpu\n", pinned, free);
}

/* Wake-to-run latency while `count` busy programs at nice `level` fill
 * every CPU: the median and worst of 100, in us. */
static void loaded_wake(int count, int level)
{
    pid_t pids[16];
    long long begin = now_ns() + 300000000LL;
    /* 4 s: 100 wake-ups 2 ms apart, even if each waits out a 20 ms slice. */
    start_busy(pids, count, begin, begin + 4000000000LL, count, level);
    while (now_ns() < begin + 100000000LL) {
        struct timespec nap = {0, 10000000};
        nanosleep(&nap, NULL);
    }
    enum { N = 100 };
    static long long samples[N];
    pthread_t other;
    wake_round = wake_seen = 0;
    pthread_create(&other, NULL, sleeper_n, (void *)(long)N);
    for (int round = 1; round <= N; round++) {
        struct timespec gap = {0, 2000000};
        nanosleep(&gap, NULL);
        pthread_mutex_lock(&wake_lock);
        wake_round = round;
        signalled_at = now_ns();
        pthread_cond_signal(&wake_up);
        while (wake_seen < round)
            pthread_cond_wait(&woken, &wake_lock);
        samples[round - 1] = ran_at - signalled_at;
        pthread_mutex_unlock(&wake_lock);
    }
    pthread_join(other, NULL);
    wait_all(pids, count); /* they end with their window */
    qsort(samples, N, sizeof samples[0], by_value);
    printf("schedbench: loaded wake, %d busy at nice %d: median %lld us, worst %lld us\n", count, level,
           samples[N / 2] / 1000, samples[N - 1] / 1000);
}

/* ---- K252: where a loaded wake-up's time goes ---------------------------
 *
 * With every CPU busy, a woken thread takes a CPU from a busy program
 * (EEVDF's wake-up preemption, sched.rs `offer_from`). If that CPU is
 * not the waker's, the kernel interrupts it (an IPI) and it switches. To
 * see what that costs, the waker is pinned to CPU 0 and the sleeper to
 * CPU 0 (the same: no interrupt - it runs when the waker blocks) or to
 * CPU 1 (another: an interrupt and a switch there), with the CPUs busy
 * and with them idle. Same programs, same kernel: only the placement
 * differs. */

static int pin_to;

static void pin(int cpu, int cpus)
{
    cpu_set_t set;
    CPU_ZERO(&set);
    if (cpu >= 0)
        CPU_SET(cpu, &set);
    else
        for (int c = 0; c < cpus && c < CPU_SETSIZE; c++)
            CPU_SET(c, &set);
    pthread_setaffinity_np(pthread_self(), sizeof set, &set);
}

static void *pinned_sleeper(void *rounds)
{
    pin(pin_to, 0);
    return sleeper_n(rounds);
}

/* 100 wake-ups 2 ms apart from CPU 0 to a thread on `to`: the median
 * and worst, in us, through `median_us` and `worst_us`. */
static void wakes_to(int to, int cpus, long long *median_us, long long *worst_us)
{
    enum { N = 100 };
    static long long samples[N];
    pthread_t other;
    pin(0, cpus);
    pin_to = to;
    wake_round = wake_seen = 0;
    pthread_create(&other, NULL, pinned_sleeper, (void *)(long)N);
    for (int round = 1; round <= N; round++) {
        struct timespec gap = {0, 2000000};
        nanosleep(&gap, NULL);
        pthread_mutex_lock(&wake_lock);
        wake_round = round;
        signalled_at = now_ns();
        pthread_cond_signal(&wake_up);
        while (wake_seen < round)
            pthread_cond_wait(&woken, &wake_lock);
        samples[round - 1] = ran_at - signalled_at;
        pthread_mutex_unlock(&wake_lock);
    }
    pthread_join(other, NULL);
    pin(-1, cpus);
    qsort(samples, N, sizeof samples[0], by_value);
    *median_us = samples[N / 2] / 1000;
    *worst_us = samples[N - 1] / 1000;
}

static void wake_split(int cpus)
{
    if (cpus < 2) {
        printf("schedbench: wake split skipped (one CPU)\n");
        return;
    }
    long long idle_m, idle_w, same_m, same_w, other_m, other_w;
    wakes_to(1, cpus, &idle_m, &idle_w);
    pid_t pids[16];
    int count = cpus > 16 ? 16 : cpus;
    long long begin = now_ns() + 300000000LL;
    /* 3 s: two rounds of 100 wake-ups 2 ms apart, with time to spare. */
    start_busy(pids, count, begin, begin + 3000000000LL, 0, 0);
    while (now_ns() < begin + 100000000LL) {
        struct timespec nap = {0, 10000000};
        nanosleep(&nap, NULL);
    }
    wakes_to(0, cpus, &same_m, &same_w);
    wakes_to(1, cpus, &other_m, &other_w);
    wait_all(pids, count);
    printf("schedbench: wake split, %d busy: same CPU median %lld us, worst %lld us; other CPU median %lld us, "
           "worst %lld us; other CPU, none busy: median %lld us, worst %lld us\n",
           count, same_m, same_w, other_m, other_w, idle_m, idle_w);
}

/* ---- K253: POSIX's real-time calls ------------------------------------
 *
 * SCHED_FIFO and SCHED_RR are the kernel's real-time class (priorities
 * -20 to -1), POSIX's 1..99 mapped onto it, within the caller's ceiling.
 * A program the shell starts has the default ceiling, so every
 * real-time request must be EPERM here - and nothing may change; a bad
 * priority is EINVAL whatever the ceiling; SCHED_OTHER keeps working.
 * (The mapping itself, both ways, is checked on the host: abi's tests.) */
static void bench_realtime(void)
{
    struct sched_param fifo = {50}, low = {0}, high = {100}, other = {0}, got = {-1};
    int policy = -1, failures = 0;
#define EXPECT(what, ok)                                                                                               \
    do {                                                                                                               \
        if (!(ok)) {                                                                                                   \
            printf("schedbench: realtime: %s failed (errno %d)\n", what, errno);                                       \
            failures++;                                                                                                \
        }                                                                                                              \
    } while (0)
    EXPECT("min/max", sched_get_priority_min(SCHED_FIFO) == 1 && sched_get_priority_max(SCHED_FIFO) == 99 &&
                          sched_get_priority_min(SCHED_RR) == 1 && sched_get_priority_max(SCHED_RR) == 99 &&
                          sched_get_priority_max(SCHED_OTHER) == 0);
    errno = 0;
    EXPECT("FIFO above the ceiling is EPERM", sched_setscheduler(0, SCHED_FIFO, &fifo) == -1 && errno == EPERM);
    errno = 0;
    EXPECT("RR above the ceiling is EPERM", sched_setscheduler(0, SCHED_RR, &fifo) == -1 && errno == EPERM);
    errno = 0;
    EXPECT("priority 0 for FIFO is EINVAL", sched_setscheduler(0, SCHED_FIFO, &low) == -1 && errno == EINVAL);
    errno = 0;
    EXPECT("priority 100 for FIFO is EINVAL", sched_setscheduler(0, SCHED_FIFO, &high) == -1 && errno == EINVAL);
    EXPECT("pthread FIFO is EPERM", pthread_setschedparam(pthread_self(), SCHED_FIFO, &fifo) == EPERM);
    EXPECT("SCHED_OTHER is set", sched_setscheduler(0, SCHED_OTHER, &other) == 0);
    EXPECT("still SCHED_OTHER", sched_getscheduler(0) == SCHED_OTHER);
    EXPECT("its priority 0", sched_getparam(0, &got) == 0 && got.sched_priority == 0);
    EXPECT("pthread reads SCHED_OTHER, 0",
           pthread_getschedparam(pthread_self(), &policy, &got) == 0 && policy == SCHED_OTHER && got.sched_priority == 0);
    setpriority(PRIO_PROCESS, 0, 5);
    EXPECT("SCHED_OTHER keeps nice 5", sched_setscheduler(0, SCHED_OTHER, &other) == 0 && getpriority(PRIO_PROCESS, 0) == 5);
    setpriority(PRIO_PROCESS, 0, 0);
#undef EXPECT
    if (failures == 0)
        printf("schedbench: realtime: FIFO and RR 1..99, EPERM above the ceiling, EINVAL out of range, SCHED_OTHER kept (K253)\n");
}

static int busy(long long from, long long to)
{
    while (now_ns() < from) {
        struct timespec nap = {0, 1000000};
        nanosleep(&nap, NULL);
    }
    long long cpu0 = cpu_ns();
    volatile unsigned long spins = 0;
    while (now_ns() < to)
        spins++;
    printf("schedbench: busy %lld ms, %lld ms cpu at nice %d\n", (to - from) / 1000000, (cpu_ns() - cpu0) / 1000000,
           getpriority(PRIO_PROCESS, 0));
    return 0;
}

int main(int argc, char **argv)
{
    if (argc >= 2 && strcmp(argv[1], "exit") == 0)
        return 0;
    if (argc >= 2 && strcmp(argv[1], "priority") == 0)
        return getpriority(PRIO_PROCESS, 0);
    if (argc >= 4 && strcmp(argv[1], "busy") == 0) {
        if (argc >= 5)
            setpriority(PRIO_PROCESS, 0, atoi(argv[4]));
        return busy(atoll(argv[2]), atoll(argv[3]));
    }
    if (argc >= 3 && strcmp(argv[1], "all") == 0) {
        long long cpu0 = cpu_ns(), start = now_ns();
        printf("schedbench: on %s CPUs\n", argv[2]);
        bench_yield();
        bench_handoff();
        bench_create();
        bench_spawn();
        bench_wake();
        bench_scale();
        bench_fair();
        int cpus = atoi(argv[2]);
        bench_nice();
        bench_inherit();
        bench_pinned(cpus);
        int count = cpus < 1 ? 1 : cpus > 16 ? 16 : cpus;
        loaded_wake(count, 0);
        loaded_wake(count, 10);
        wake_split(cpus);
        bench_realtime();
        printf("schedbench: done in %lld ms, %lld ms cpu\n", (now_ns() - start) / 1000000, (cpu_ns() - cpu0) / 1000000);
        return 0;
    }
    printf("usage: schedbench all CPUS | exit | busy FROM TO\n");
    return 2;
}
