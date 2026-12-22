/* threads.c - threads in a C program, checked on TheTaaJ by
 * thread-test.sh, with 4 CPUs:
 *
 *   with files threads        the checks; "threads: N checks, all passed"
 *   threads exit              a thread calls exit(7) while the others
 *                             wait: on a mutex, a condition, a pipe, a
 *                             join. The program ends, with 7
 *   threads last              main calls pthread_exit; the program ends
 *                             with the last thread, as exit(0) would,
 *                             its printf flushed
 *   threads speed             the same work on 1 thread and on 4, timed
 *
 * A _Thread_local variable is a real one (since journal entry 099): in
 * each thread's own TLS block, at a fixed offset from its thread
 * pointer (libc/src/threads.rs makes the blocks). */

#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <semaphore.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static int checks, failures;

static void check(int held, const char *what)
{
    checks++;
    if (!held) {
        failures++;
        printf("threads: failed: %s\n", what);
    }
}

static void pause_ms(long ms)
{
    struct timespec t = { ms / 1000, (ms % 1000) * 1000000L };
    nanosleep(&t, NULL);
}

static double now(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (double)t.tv_sec + (double)t.tv_nsec / 1e9;
}

/* ---- create, join, what a thread returns ---- */

static void *twice(void *argument)
{
    return (void *)((long)argument * 2);
}

static void *exits_early(void *argument)
{
    pthread_exit((void *)((long)argument + 100));
    return NULL; /* not reached */
}

static void create_and_join(void)
{
    pthread_t threads[16];
    int made = 0;
    for (long n = 0; n < 16; n++)
        made += pthread_create(&threads[n], NULL, twice, (void *)n) == 0;
    check(made == 16, "16 threads made");
    int right = 0;
    for (long n = 0; n < made; n++) {
        void *result = NULL;
        right += pthread_join(threads[n], &result) == 0 && (long)result == n * 2;
    }
    check(right == 16, "each thread's return value, through pthread_join");

    pthread_t early;
    void *result = NULL;
    check(pthread_create(&early, NULL, exits_early, (void *)5) == 0 && pthread_join(early, &result) == 0
              && (long)result == 105,
          "pthread_exit's value, through pthread_join");
    check(pthread_equal(pthread_self(), pthread_self()) && !pthread_equal(pthread_self(), early),
          "pthread_self and pthread_equal");

    /* Many rounds: the stacks and records of ended threads are given
     * back, or this would run out. */
    int rounds = 0;
    for (long n = 0; n < 300; n++) {
        pthread_t t;
        void *r;
        if (pthread_create(&t, NULL, twice, (void *)n) != 0 || pthread_join(t, &r) != 0 || (long)r != n * 2)
            break;
        rounds++;
    }
    check(rounds == 300, "300 threads made and joined, one after another");
}

/* ---- a lock many threads want ---- */

static pthread_mutex_t counter_lock = PTHREAD_MUTEX_INITIALIZER;
static long counter;
#define ADDS 100000

static void *add_many(void *unused)
{
    (void)unused;
    for (int n = 0; n < ADDS; n++) {
        pthread_mutex_lock(&counter_lock);
        counter++;
        pthread_mutex_unlock(&counter_lock);
    }
    return NULL;
}

/* malloc and free from many threads at once: the heap has one lock. A
 * block given to two threads would show the other's mark. */
static void *allocate_many(void *argument)
{
    unsigned char mark = (unsigned char)(long)argument;
    unsigned char *kept[32] = { 0 };
    long wrong = 0;
    for (int n = 0; n < 20000; n++) {
        int slot = n % 32;
        size_t size = (size_t)(n % 200 + 1);
        if (kept[slot] != NULL) {
            for (size_t i = 0; i < (size_t)((n - 32) % 200 + 1); i++)
                wrong += kept[slot][i] != mark;
            free(kept[slot]);
        }
        kept[slot] = malloc(size);
        if (kept[slot] == NULL)
            return (void *)1L;
        memset(kept[slot], mark, size);
    }
    for (int slot = 0; slot < 32; slot++)
        free(kept[slot]);
    return (void *)wrong;
}

static void contention(void)
{
    pthread_t allocators[4];
    for (long n = 0; n < 4; n++)
        pthread_create(&allocators[n], NULL, allocate_many, (void *)(n + 1));
    long wrong = 0;
    for (int n = 0; n < 4; n++) {
        void *result;
        pthread_join(allocators[n], &result);
        wrong += (long)result;
    }
    check(wrong == 0, "4 threads malloc and free 20,000 blocks each at once: every block kept its own bytes");

    pthread_t threads[8];
    counter = 0;
    for (int n = 0; n < 8; n++)
        pthread_create(&threads[n], NULL, add_many, NULL);
    for (int n = 0; n < 8; n++)
        pthread_join(threads[n], NULL);
    check(counter == 8L * ADDS, "8 threads add 100,000 each under one mutex: 800,000, none lost");
}

/* ---- the kinds of mutex ---- */

static pthread_mutex_t held_elsewhere = PTHREAD_MUTEX_INITIALIZER;
static int tried, unlocked_by_other;

static void *try_held(void *unused)
{
    (void)unused;
    tried = pthread_mutex_trylock(&held_elsewhere);
    unlocked_by_other = pthread_mutex_unlock(&held_elsewhere);
    return NULL;
}

static void mutex_kinds(void)
{
    pthread_mutex_lock(&held_elsewhere);
    pthread_t t;
    pthread_create(&t, NULL, try_held, NULL);
    pthread_join(t, NULL);
    check(tried == EBUSY, "trylock of a mutex another thread holds: EBUSY");
    check(unlocked_by_other == EPERM, "unlock by a thread that doesn't hold it: EPERM");
    check(pthread_mutex_lock(&held_elsewhere) == EDEADLK, "a normal mutex locked again by its holder: EDEADLK");
    pthread_mutex_unlock(&held_elsewhere);

    pthread_mutexattr_t attr;
    pthread_mutex_t recursive;
    pthread_mutexattr_init(&attr);
    pthread_mutexattr_settype(&attr, PTHREAD_MUTEX_RECURSIVE);
    pthread_mutex_init(&recursive, &attr);
    int twice_locked = pthread_mutex_lock(&recursive) == 0 && pthread_mutex_lock(&recursive) == 0;
    pthread_mutex_unlock(&recursive);
    check(twice_locked && pthread_mutex_destroy(&recursive) == EBUSY, "a recursive mutex counts: held once more");
    pthread_mutex_unlock(&recursive);
    check(pthread_mutex_destroy(&recursive) == 0, "and is free after as many unlocks");
}

/* ---- broadcasts: every waiter back, through the mutex (K70) ----
 * Each round, 8 threads wait on one condition; the main thread waits
 * for all 8 to arrive, moves the generation on and broadcasts. Since
 * K70 a broadcast wakes one waiter and moves the others to the mutex,
 * each woken by the unlock before it: one lost link in that chain and
 * a waiter sleeps for ever, and this hangs. */

#define WAITERS 8
#define ROUNDS 500
static pthread_mutex_t round_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t round_go = PTHREAD_COND_INITIALIZER;
static pthread_cond_t round_all_here = PTHREAD_COND_INITIALIZER;
static int generation, arrived;

static void *round_waiter(void *unused)
{
    (void)unused;
    for (int r = 1; r <= ROUNDS; r++) {
        pthread_mutex_lock(&round_lock);
        if (++arrived == WAITERS * r)
            pthread_cond_signal(&round_all_here);
        while (generation < r)
            pthread_cond_wait(&round_go, &round_lock);
        pthread_mutex_unlock(&round_lock);
    }
    return NULL;
}

static void broadcasts(void)
{
    pthread_t waiters[WAITERS];
    for (int n = 0; n < WAITERS; n++)
        pthread_create(&waiters[n], NULL, round_waiter, NULL);
    for (int r = 1; r <= ROUNDS; r++) {
        pthread_mutex_lock(&round_lock);
        while (arrived < WAITERS * r)
            pthread_cond_wait(&round_all_here, &round_lock);
        generation = r;
        pthread_cond_broadcast(&round_go);
        pthread_mutex_unlock(&round_lock);
    }
    for (int n = 0; n < WAITERS; n++)
        pthread_join(waiters[n], NULL);
    check(arrived == WAITERS * ROUNDS, "500 broadcasts to 8 waiters: every waiter back every time");
}

/* ---- J59: semaphores, barriers, spin locks, cancelling, pthread_kill ---- */

static sem_t items;
static long sem_sum;
static pthread_spinlock_t sum_lock;

static void *sem_consumer(void *unused)
{
    (void)unused;
    for (int n = 0; n < 1000; n++) {
        sem_wait(&items);
        pthread_spin_lock(&sum_lock);
        sem_sum++;
        pthread_spin_unlock(&sum_lock);
    }
    return NULL;
}

#define BARRIER_THREADS 4
static pthread_barrier_t barrier;
static int barrier_phase[BARRIER_THREADS], barrier_wrong, serial_threads;

static void *barrier_runner(void *argument)
{
    long me = (long)argument;
    for (int phase = 1; phase <= 200; phase++) {
        barrier_phase[me] = phase;
        if (pthread_barrier_wait(&barrier) == PTHREAD_BARRIER_SERIAL_THREAD)
            __atomic_fetch_add(&serial_threads, 1, __ATOMIC_RELAXED);
        /* Past the barrier: everyone has reached this phase. */
        for (int n = 0; n < BARRIER_THREADS; n++)
            if (barrier_phase[n] < phase)
                __atomic_fetch_add(&barrier_wrong, 1, __ATOMIC_RELAXED);
        pthread_barrier_wait(&barrier);
    }
    return NULL;
}

static volatile int spinning_until_cancelled;
static void *cancelled_thread(void *unused)
{
    (void)unused;
    spinning_until_cancelled = 1;
    for (;;)
        pthread_testcancel();
    return NULL;
}

/* Cancelling inside a wait already begun (J59): each victim tells it is
 * about to wait, and the main thread gives it time to be asleep. */
static pthread_mutex_t cancel_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cancel_never = PTHREAD_COND_INITIALIZER;
static sem_t cancel_sem, cancel_hold;
static volatile int about_to_wait, cleanups_run, posted_seen;

static void unlock_on_cancel(void *mutex)
{
    cleanups_run++;
    pthread_mutex_unlock(mutex);
}

static void count_cleanup(void *unused)
{
    (void)unused;
    cleanups_run++;
}

static void *waits_on_a_condition(void *unused)
{
    (void)unused;
    pthread_mutex_lock(&cancel_lock);
    pthread_cleanup_push(unlock_on_cancel, &cancel_lock);
    about_to_wait = 1;
    for (;;)
        pthread_cond_wait(&cancel_never, &cancel_lock);
    pthread_cleanup_pop(1);
    return NULL;
}

static void *waits_on_a_semaphore(void *unused)
{
    (void)unused;
    pthread_cleanup_push(count_cleanup, NULL);
    about_to_wait = 1;
    sem_wait(&cancel_sem);
    pthread_cleanup_pop(0);
    return NULL;
}

static void *held_forever(void *unused)
{
    (void)unused;
    sem_wait(&cancel_hold);
    return NULL;
}

static void *waits_to_join(void *other)
{
    about_to_wait = 1;
    pthread_join(*(pthread_t *)other, NULL);
    return NULL;
}

static void *refuses_to_be_cancelled(void *unused)
{
    (void)unused;
    pthread_setcancelstate(PTHREAD_CANCEL_DISABLE, NULL);
    about_to_wait = 1;
    sem_wait(&cancel_sem); /* not cut short: cancelling is off */
    posted_seen = 1;
    pthread_setcancelstate(PTHREAD_CANCEL_ENABLE, NULL);
    pthread_testcancel();
    return NULL;
}

/* Starts `body`, waits until it is about to wait and 30 ms more (asleep
 * by then), cancels it and joins it: what it ended with. */
static void *cancel_while_waiting(void *(*body)(void *), void *argument)
{
    pthread_t victim;
    void *result = NULL;
    about_to_wait = 0;
    pthread_create(&victim, NULL, body, argument);
    while (!about_to_wait)
        sched_yield();
    struct timespec pause = {0, 30 * 1000 * 1000};
    nanosleep(&pause, NULL);
    pthread_cancel(victim);
    pthread_join(victim, &result);
    return result;
}

/* Robust mutexes (J59): a thread ends holding one, while another waits. */
static pthread_mutex_t robust_lock;
static pthread_mutex_t plain_lock = PTHREAD_MUTEX_INITIALIZER;
static volatile int robust_holding;

static void *dies_holding(void *unused)
{
    (void)unused;
    pthread_mutex_lock(&robust_lock);
    robust_holding = 1;
    struct timespec pause = {0, 30 * 1000 * 1000};
    nanosleep(&pause, NULL); /* the waiter is asleep on it by now */
    return NULL;             /* ends holding it */
}

static void *waits_for_the_dead(void *result)
{
    *(int *)result = pthread_mutex_lock(&robust_lock);
    return NULL;
}

static void robust_mutexes(void)
{
    pthread_mutexattr_t attr;
    pthread_mutexattr_init(&attr);
    int robust = -1;
    check(pthread_mutexattr_setrobust(&attr, PTHREAD_MUTEX_ROBUST) == 0 && pthread_mutexattr_getrobust(&attr, &robust) == 0 && robust == 1,
          "pthread_mutexattr_setrobust: robust");
    pthread_mutex_init(&robust_lock, &attr);

    /* Its owner ends while another thread waits on it: woken, it gets
     * the mutex with EOWNERDEAD; made consistent, it is a mutex again. */
    pthread_t owner, waiter;
    int got = -1;
    robust_holding = 0;
    pthread_create(&owner, NULL, dies_holding, NULL);
    while (!robust_holding)
        sched_yield();
    pthread_create(&waiter, NULL, waits_for_the_dead, &got);
    pthread_join(owner, NULL);
    pthread_join(waiter, NULL);
    check(got == EOWNERDEAD, "a robust mutex whose owner ended: the waiter woken, with EOWNERDEAD");
    /* The waiter ended holding it too, inconsistent: this thread now. */
    check(pthread_mutex_lock(&robust_lock) == EOWNERDEAD, "and again when that one ended holding it");
    check(pthread_mutex_consistent(&robust_lock) == 0, "pthread_mutex_consistent by its holder");
    check(pthread_mutex_unlock(&robust_lock) == 0 && pthread_mutex_lock(&robust_lock) == 0, "then an ordinary mutex: unlocked, locked");
    pthread_mutex_unlock(&robust_lock);

    /* Not made consistent: unlocked so, it is broken for good. */
    robust_holding = 0;
    pthread_create(&owner, NULL, dies_holding, NULL);
    pthread_join(owner, NULL);
    check(pthread_mutex_trylock(&robust_lock) == EOWNERDEAD, "pthread_mutex_trylock on one whose owner ended: EOWNERDEAD");
    pthread_mutex_unlock(&robust_lock);
    check(pthread_mutex_lock(&robust_lock) == ENOTRECOVERABLE, "unlocked without pthread_mutex_consistent: ENOTRECOVERABLE");
    check(pthread_mutex_consistent(&plain_lock) == EINVAL, "pthread_mutex_consistent on a mutex that is not robust: EINVAL");
    pthread_mutexattr_destroy(&attr);
}

static void cancelling_inside_waits(void)
{
    sem_init(&cancel_sem, 0, 0);
    sem_init(&cancel_hold, 0, 0);
    cleanups_run = 0;
    check(cancel_while_waiting(waits_on_a_condition, NULL) == PTHREAD_CANCELED && cleanups_run == 1,
          "pthread_cancel inside pthread_cond_wait: ended, its cleanup handler run");
    check(pthread_mutex_trylock(&cancel_lock) == 0, "and the mutex, taken back in the wait, let go by the handler");
    pthread_mutex_unlock(&cancel_lock);
    cleanups_run = 0;
    check(cancel_while_waiting(waits_on_a_semaphore, NULL) == PTHREAD_CANCELED && cleanups_run == 1,
          "pthread_cancel inside sem_wait: ended, its cleanup handler run");
    pthread_t held;
    pthread_create(&held, NULL, held_forever, NULL);
    check(cancel_while_waiting(waits_to_join, &held) == PTHREAD_CANCELED, "pthread_cancel inside pthread_join: ended");
    sem_post(&cancel_hold);
    check(pthread_join(held, NULL) == 0, "and the thread it waited for, still joinable");

    /* Off: the wait goes on until the post; the cancel then comes at the
     * next cancellation point. */
    pthread_t refuser;
    void *result = NULL;
    about_to_wait = posted_seen = 0;
    pthread_create(&refuser, NULL, refuses_to_be_cancelled, NULL);
    while (!about_to_wait)
        sched_yield();
    struct timespec pause = {0, 30 * 1000 * 1000};
    nanosleep(&pause, NULL);
    pthread_cancel(refuser);
    nanosleep(&pause, NULL);
    int still = posted_seen;
    sem_post(&cancel_sem);
    pthread_join(refuser, &result);
    check(!still && posted_seen && result == PTHREAD_CANCELED,
          "cancelling off: the wait not cut short; cancelled at the next point after");

    cleanups_run = 0;
    pthread_cleanup_push(count_cleanup, NULL);
    pthread_cleanup_pop(0);
    pthread_cleanup_push(count_cleanup, NULL);
    pthread_cleanup_pop(1);
    check(cleanups_run == 1, "pthread_cleanup_pop: run only when asked");
    sem_destroy(&cancel_sem);
    sem_destroy(&cancel_hold);
}

/* ---- process-shared mutexes, conditions and semaphores (K211) ----
 * Here in one program, where they must work as the private ones do: the
 * kernel meets their waiters by memory object where the memory is one,
 * and by address here. threadcheck meets one word through two mappings. */
static pthread_mutex_t shared_mutex;
static pthread_cond_t shared_cond;
static sem_t shared_sem;
static int shared_count, shared_ready;

static void *shared_worker(void *argument)
{
    (void)argument;
    for (int n = 0; n < 2000; n++) {
        pthread_mutex_lock(&shared_mutex);
        shared_count++;
        pthread_mutex_unlock(&shared_mutex);
    }
    pthread_mutex_lock(&shared_mutex);
    while (!shared_ready)
        pthread_cond_wait(&shared_cond, &shared_mutex);
    pthread_mutex_unlock(&shared_mutex);
    sem_post(&shared_sem);
    return NULL;
}

static void shared_objects(void)
{
    pthread_mutexattr_t ma;
    pthread_condattr_t ca;
    int shared = -1;
    clockid_t clock = -1;
    pthread_mutexattr_init(&ma);
    check(pthread_mutexattr_setpshared(&ma, PTHREAD_PROCESS_SHARED) == 0, "pthread_mutexattr_setpshared (K211)");
    check(pthread_mutexattr_setpshared(&ma, 7) == EINVAL, "pthread_mutexattr_setpshared refuses 7");
    pthread_mutexattr_settype(&ma, PTHREAD_MUTEX_NORMAL);
    pthread_mutexattr_getpshared(&ma, &shared);
    check(shared == PTHREAD_PROCESS_SHARED, "a mutex attribute stays process-shared after settype (K211)");
    pthread_mutex_init(&shared_mutex, &ma);
    pthread_condattr_init(&ca);
    pthread_condattr_setclock(&ca, CLOCK_MONOTONIC);
    pthread_condattr_setpshared(&ca, PTHREAD_PROCESS_SHARED);
    shared = -1;
    pthread_condattr_getclock(&ca, &clock);
    pthread_condattr_getpshared(&ca, &shared);
    check(clock == CLOCK_MONOTONIC && shared == PTHREAD_PROCESS_SHARED, "a condition attribute keeps its clock and process-shared (K211)");
    pthread_cond_init(&shared_cond, &ca);
    sem_init(&shared_sem, 1, 0);
    pthread_t workers[4];
    for (int n = 0; n < 4; n++)
        pthread_create(&workers[n], NULL, shared_worker, NULL);
    pause_ms(50);
    pthread_mutex_lock(&shared_mutex);
    shared_ready = 1;
    pthread_cond_broadcast(&shared_cond);
    pthread_mutex_unlock(&shared_mutex);
    for (int n = 0; n < 4; n++)
        sem_wait(&shared_sem);
    for (int n = 0; n < 4; n++)
        pthread_join(workers[n], NULL);
    check(shared_count == 8000, "a process-shared mutex kept 4 threads' 8000 additions exact (K211)");
}

static void posix_extras(void)
{
    sem_init(&items, 0, 0);
    pthread_spin_init(&sum_lock, PTHREAD_PROCESS_PRIVATE);
    pthread_t consumers[3];
    for (int n = 0; n < 3; n++)
        pthread_create(&consumers[n], NULL, sem_consumer, NULL);
    for (int n = 0; n < 3000; n++)
        sem_post(&items);
    for (int n = 0; n < 3; n++)
        pthread_join(consumers[n], NULL);
    int value = -1;
    sem_getvalue(&items, &value);
    check(sem_sum == 3000 && value == 0, "a semaphore: 3,000 posts taken by 3 threads, each once, under a spin lock");
    check(sem_trywait(&items) == -1 && errno == EAGAIN, "sem_trywait on 0: EAGAIN");
    struct timespec soon;
    clock_gettime(CLOCK_REALTIME, &soon);
    soon.tv_nsec += 50 * 1000 * 1000;
    if (soon.tv_nsec >= 1000000000) {
        soon.tv_sec++;
        soon.tv_nsec -= 1000000000;
    }
    check(sem_timedwait(&items, &soon) == -1 && errno == ETIMEDOUT, "sem_timedwait on 0: ETIMEDOUT");
    sem_post(&items);
    check(sem_timedwait(&items, &soon) == 0, "sem_timedwait with one there: had at once, deadline past or not");
    /* Named semaphores are real since named-sem-1 (over /shm, which
     * this program is not given): a name never made, opened without
     * O_CREAT, fails - with ENOENT, or a refusal where there is no /shm -
     * not ENOSYS any more. clib checks them whole, with /shm (m4-all-1's
     * first test64: this check still wanted ENOSYS). */
    errno = 0;
    sem_t *never = sem_open("/x", 0);
    int no_named = errno;
    if (never != SEM_FAILED || no_named == ENOSYS || no_named == 0)
        printf("threads: sem_open of a name never made: %s, errno %d\n", never == SEM_FAILED ? "failed" : "opened", no_named);
    check(never == SEM_FAILED && no_named != ENOSYS && no_named != 0, "a named semaphore never made, opened without O_CREAT: an error, not ENOSYS");
    sem_destroy(&items);

    pthread_barrier_init(&barrier, NULL, BARRIER_THREADS);
    pthread_t runners[BARRIER_THREADS];
    for (long n = 0; n < BARRIER_THREADS; n++)
        pthread_create(&runners[n], NULL, barrier_runner, (void *)n);
    for (int n = 0; n < BARRIER_THREADS; n++)
        pthread_join(runners[n], NULL);
    check(barrier_wrong == 0 && serial_threads == 200, "a barrier: 4 threads, 200 phases, none ahead; one serial thread a phase");
    check(pthread_barrier_destroy(&barrier) == 0, "and destroyed when empty");

    pthread_spinlock_t spin;
    pthread_spin_init(&spin, PTHREAD_PROCESS_PRIVATE);
    pthread_spin_lock(&spin);
    check(pthread_spin_trylock(&spin) == EBUSY, "a held spin lock: EBUSY");
    pthread_spin_unlock(&spin);
    check(pthread_spin_trylock(&spin) == 0, "and free once unlocked");

    pthread_t victim;
    void *result = NULL;
    pthread_create(&victim, NULL, cancelled_thread, NULL);
    while (!spinning_until_cancelled)
        sched_yield();
    check(pthread_kill(victim, 0) == 0, "pthread_kill(thread, 0): it is there");
    pthread_cancel(victim);
    pthread_join(victim, &result);
    check(result == PTHREAD_CANCELED, "pthread_cancel: it ended at pthread_testcancel, with PTHREAD_CANCELED");
    int old = -1;
    check(pthread_setcancelstate(PTHREAD_CANCEL_DISABLE, &old) == 0 && old == PTHREAD_CANCEL_ENABLE, "cancel state: enabled, then disabled");
    pthread_setcancelstate(PTHREAD_CANCEL_ENABLE, NULL);
    check(pthread_setcanceltype(PTHREAD_CANCEL_ASYNCHRONOUS, NULL) == EINVAL, "asynchronous cancelling: refused");
}

/* ---- conditions: a queue between producers and consumers ---- */

#define ITEMS 20000
static pthread_mutex_t queue_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t not_empty = PTHREAD_COND_INITIALIZER;
static pthread_cond_t not_full = PTHREAD_COND_INITIALIZER;
static int queue[16], queue_head, queue_count;
static long taken_sum;
static int taken_count;

static void *produce(void *argument)
{
    long first = (long)argument;
    for (long n = first; n < first + ITEMS / 2; n++) {
        pthread_mutex_lock(&queue_lock);
        while (queue_count == 16)
            pthread_cond_wait(&not_full, &queue_lock);
        queue[(queue_head + queue_count++) % 16] = (int)n;
        pthread_cond_signal(&not_empty);
        pthread_mutex_unlock(&queue_lock);
    }
    return NULL;
}

static void *consume(void *unused)
{
    (void)unused;
    for (;;) {
        pthread_mutex_lock(&queue_lock);
        while (queue_count == 0 && taken_count < ITEMS)
            pthread_cond_wait(&not_empty, &queue_lock);
        if (taken_count == ITEMS) {
            pthread_mutex_unlock(&queue_lock);
            return NULL;
        }
        int item = queue[queue_head];
        queue_head = (queue_head + 1) % 16;
        queue_count--;
        taken_sum += item;
        if (++taken_count == ITEMS)
            pthread_cond_broadcast(&not_empty); /* the other consumers: done */
        pthread_cond_signal(&not_full);
        pthread_mutex_unlock(&queue_lock);
    }
}

static void conditions(void)
{
    pthread_t producers[2], consumers[3];
    pthread_create(&producers[0], NULL, produce, (void *)0L);
    pthread_create(&producers[1], NULL, produce, (void *)(long)(ITEMS / 2));
    for (int n = 0; n < 3; n++)
        pthread_create(&consumers[n], NULL, consume, NULL);
    for (int n = 0; n < 2; n++)
        pthread_join(producers[n], NULL);
    for (int n = 0; n < 3; n++)
        pthread_join(consumers[n], NULL);
    check(taken_count == ITEMS && taken_sum == (long)ITEMS * (ITEMS - 1) / 2,
          "2 producers, 3 consumers, a queue of 16: all 20,000 items taken once");

    /* Nobody signals: it waits out its time, and not less. */
    pthread_cond_t never = PTHREAD_COND_INITIALIZER;
    pthread_mutex_lock(&queue_lock);
    struct timespec deadline;
    clock_gettime(CLOCK_REALTIME, &deadline);
    deadline.tv_nsec += 80 * 1000000L;
    if (deadline.tv_nsec >= 1000000000L) {
        deadline.tv_sec++;
        deadline.tv_nsec -= 1000000000L;
    }
    double start = now();
    int waited = pthread_cond_timedwait(&never, &queue_lock, &deadline);
    double took = now() - start;
    pthread_mutex_unlock(&queue_lock);
    check(waited == ETIMEDOUT && took >= 0.07, "pthread_cond_timedwait with nobody to signal: ETIMEDOUT, after its time");
}

/* ---- many readers or one writer ---- */

static pthread_rwlock_t pair_lock = PTHREAD_RWLOCK_INITIALIZER;
static long pair_a, pair_b;
static int torn;

static void *write_pairs(void *unused)
{
    (void)unused;
    for (int n = 0; n < 20000; n++) {
        pthread_rwlock_wrlock(&pair_lock);
        pair_a++;
        pair_b++;
        pthread_rwlock_unlock(&pair_lock);
    }
    return NULL;
}

static void *read_pairs(void *unused)
{
    (void)unused;
    for (int n = 0; n < 20000; n++) {
        pthread_rwlock_rdlock(&pair_lock);
        if (pair_a != pair_b)
            torn++;
        pthread_rwlock_unlock(&pair_lock);
    }
    return NULL;
}

static void rwlocks(void)
{
    pthread_t threads[4];
    pthread_create(&threads[0], NULL, write_pairs, NULL);
    pthread_create(&threads[1], NULL, write_pairs, NULL);
    pthread_create(&threads[2], NULL, read_pairs, NULL);
    pthread_create(&threads[3], NULL, read_pairs, NULL);
    for (int n = 0; n < 4; n++)
        pthread_join(threads[n], NULL);
    check(torn == 0 && pair_a == 40000 && pair_b == 40000, "a rwlock: readers never see half a write, no write lost");
}

/* ---- once, keys, thread-local variables, errno ---- */

static pthread_once_t once = PTHREAD_ONCE_INIT;
static int once_calls;
static pthread_key_t key;
static int destroyed, destroyed_right;
static _Thread_local int mine = 5;
static int locals_right, errnos_right;

static void once_only(void)
{
    once_calls++;
}

static void destroy(void *value)
{
    pthread_mutex_lock(&counter_lock);
    destroyed++;
    destroyed_right += (long)value >= 1 && (long)value <= 8;
    pthread_mutex_unlock(&counter_lock);
}

static void *per_thread(void *argument)
{
    long me = (long)argument;
    pthread_once(&once, once_only);
    pthread_setspecific(key, (void *)me);
    int fresh = mine == 5; /* every thread's copy starts from 5 */
    mine = (int)me * 10;
    errno = (int)me;
    pause_ms(20); /* the others write theirs meanwhile */
    pthread_mutex_lock(&counter_lock);
    locals_right += fresh && mine == me * 10;
    errnos_right += errno == me && (long)pthread_getspecific(key) == me;
    pthread_mutex_unlock(&counter_lock);
    return NULL;
}

static void per_thread_things(void)
{
    check(pthread_key_create(&key, destroy) == 0, "a key, with a destructor");
    pthread_t threads[8];
    for (long n = 0; n < 8; n++)
        pthread_create(&threads[n], NULL, per_thread, (void *)(n + 1));
    for (int n = 0; n < 8; n++)
        pthread_join(threads[n], NULL);
    check(once_calls == 1, "pthread_once from 8 threads: called once");
    check(locals_right == 8, "a _Thread_local variable: each of 8 threads its own, from its starting value");
    check(errnos_right == 8, "errno and a key's value: each thread its own");
    check(destroyed == 8 && destroyed_right == 8, "the key's destructor, once for each thread, with its value");
    check(mine == 5 && pthread_getspecific(key) == NULL, "the main thread's own copies untouched");
}

/* ---- detached threads ---- */

static pthread_mutex_t detached_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t detached_done = PTHREAD_COND_INITIALIZER;
static int detached_ended;

static void *detached_work(void *unused)
{
    (void)unused;
    pthread_mutex_lock(&detached_lock);
    detached_ended++;
    pthread_cond_signal(&detached_done);
    pthread_mutex_unlock(&detached_lock);
    return NULL;
}

static void detached(void)
{
    pthread_attr_t attr;
    pthread_attr_init(&attr);
    pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
    pthread_attr_setstacksize(&attr, 64 * 1024);
    unsigned long size = 0;
    pthread_attr_getstacksize(&attr, &size);
    check(size == 64 * 1024, "a thread's stack size, in its attributes");
    int made = 0;
    /* More than the kernel lets a process have at once (THREADS_MAX,
     * 64): an ended detached thread must be given back. */
    for (int n = 0; n < 200; n++) {
        pthread_t t;
        if (pthread_create(&t, &attr, detached_work, NULL) != 0)
            break;
        made++;
        if (n % 20 == 19) {
            pthread_mutex_lock(&detached_lock);
            while (detached_ended < made)
                pthread_cond_wait(&detached_done, &detached_lock);
            pthread_mutex_unlock(&detached_lock);
        }
    }
    check(made == 200 && detached_ended == 200, "200 detached threads, made 20 at a time, all ran");
    pthread_t t;
    check(pthread_create(&t, NULL, twice, (void *)1L) == 0 && pthread_join(t, NULL) == 0,
          "and threads can still be made after them");
}

/* ---- I/O from threads: one thread waits on a pipe while another
 * writes to it, and printf from many threads ---- */

static int pipe_ends[2];
static char heard[64];

static void *listen_pipe(void *unused)
{
    (void)unused;
    ssize_t n = read(pipe_ends[0], heard, sizeof heard - 1);
    if (n > 0)
        heard[n] = '\0';
    return NULL;
}

static FILE *shared;

static void *write_lines(void *argument)
{
    long me = (long)argument;
    for (int n = 0; n < 200; n++)
        fprintf(shared, "thread %ld line %03d: the quick brown fox jumps over the lazy dog\n", me, n);
    return NULL;
}

static void input_output(void)
{
    /* The reader waits in read() first; the write has to get past it.
     * (With the descriptor table locked during a read, as it was, the
     * write would wait for the read and the read for the write.) */
    check(pipe(pipe_ends) == 0, "a pipe");
    pthread_t reader;
    pthread_create(&reader, NULL, listen_pipe, NULL);
    pause_ms(50);
    check(write(pipe_ends[1], "across threads", 14) == 14, "a write to a pipe another thread is reading");
    pthread_join(reader, NULL);
    check(strcmp(heard, "across threads") == 0, "and that thread read it");
    close(pipe_ends[0]);
    close(pipe_ends[1]);

    shared = fopen("lines.txt", "w");
    check(shared != NULL, "a file to share");
    if (shared == NULL)
        return;
    pthread_t writers[4];
    for (long n = 0; n < 4; n++)
        pthread_create(&writers[n], NULL, write_lines, (void *)n);
    for (int n = 0; n < 4; n++)
        pthread_join(writers[n], NULL);
    fclose(shared);
    FILE *back = fopen("lines.txt", "r");
    char line[128];
    int lines = 0, whole = 0, next[4] = { 0, 0, 0, 0 }, in_order = 1;
    while (back != NULL && fgets(line, sizeof line, back) != NULL) {
        long who;
        int number;
        char tail[80];
        lines++;
        if (sscanf(line, "thread %ld line %d: %79[^\n]", &who, &number, tail) == 3 && who >= 0 && who < 4
            && strcmp(tail, "the quick brown fox jumps over the lazy dog") == 0) {
            whole++;
            in_order &= number == next[who]++;
        }
    }
    if (back != NULL)
        fclose(back);
    check(lines == 800 && whole == 800, "4 threads fprintf 200 lines each to one FILE: 800 whole lines");
    check(in_order, "and each thread's lines in its own order");
    unlink("lines.txt");
}

/* ---- threads exit: the program ends with whoever calls exit ---- */

static pthread_mutex_t never_free = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t never_signalled = PTHREAD_COND_INITIALIZER;

static void *wait_mutex(void *unused)
{
    (void)unused;
    pthread_mutex_lock(&never_free);
    return NULL;
}

static void *wait_condition(void *unused)
{
    (void)unused;
    pthread_mutex_t mutex = PTHREAD_MUTEX_INITIALIZER;
    pthread_mutex_lock(&mutex);
    pthread_cond_wait(&never_signalled, &mutex);
    return NULL;
}

static void *wait_pipe(void *unused)
{
    (void)unused;
    char byte;
    read(pipe_ends[0], &byte, 1);
    return NULL;
}

static void *spin(void *unused)
{
    (void)unused;
    for (volatile unsigned long n = 0;; n++)
        ;
    return NULL;
}

static void *end_it(void *unused)
{
    (void)unused;
    pause_ms(100);
    printf("threads: exit(7) from a thread, with others waiting and one spinning\n");
    exit(7);
}

static int exit_from_thread(void)
{
    pthread_t t;
    pipe(pipe_ends);
    pthread_mutex_lock(&never_free);
    pthread_create(&t, NULL, wait_mutex, NULL);
    pthread_create(&t, NULL, wait_condition, NULL);
    pthread_create(&t, NULL, wait_pipe, NULL);
    pthread_create(&t, NULL, spin, NULL);
    pthread_create(&t, NULL, end_it, NULL);
    pthread_join(t, NULL); /* end_it never returns */
    printf("threads: not reached\n");
    return 1;
}

/* ---- threads last: main leaves first ---- */

static void *outlive_main(void *unused)
{
    (void)unused;
    pause_ms(100);
    printf("threads: the last thread ends the program");
    /* No new line, and no fflush: exit's flush must send it. */
    return NULL;
}

static int main_leaves_first(void)
{
    pthread_t t;
    pthread_create(&t, NULL, outlive_main, NULL);
    pthread_detach(t);
    pthread_exit(NULL);
}

/* ---- threads speed ---- */

/* xorshift: each step needs the last, and no compiler can skip to the
 * end. The answer is kept (`sink`), so the work can't be dropped. */
static volatile unsigned long sink;

static void *work(void *argument)
{
    unsigned long n = (unsigned long)argument, x = 88172645463325252UL;
    for (unsigned long i = 0; i < n; i++) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
    }
    sink = x;
    return NULL;
}

static int speed(void)
{
    const unsigned long total = 200000000UL;
    double start = now();
    work((void *)total);
    double one = now() - start;
    pthread_t threads[4];
    start = now();
    for (int n = 0; n < 4; n++)
        pthread_create(&threads[n], NULL, work, (void *)(total / 4));
    for (int n = 0; n < 4; n++)
        pthread_join(threads[n], NULL);
    double four = now() - start;
    printf("threads: the same work: 1 thread %.2f s, 4 threads %.2f s (%.1f times as fast)\n", one, four, one / four);
    return 0;
}

int main(int argc, char **argv)
{
    if (argc > 1 && strcmp(argv[1], "exit") == 0)
        return exit_from_thread();
    if (argc > 1 && strcmp(argv[1], "last") == 0)
        return main_leaves_first();
    if (argc > 1 && strcmp(argv[1], "speed") == 0)
        return speed();
    create_and_join();
    contention();
    mutex_kinds();
    conditions();
    broadcasts();
    posix_extras();
    shared_objects();
    cancelling_inside_waits();
    robust_mutexes();
    rwlocks();
    per_thread_things();
    detached();
    input_output();
    if (failures != 0) {
        printf("threads: %d of %d checks failed\n", failures, checks);
        return 1;
    }
    printf("threads: %d checks, all passed\n", checks);
    return 0;
}
