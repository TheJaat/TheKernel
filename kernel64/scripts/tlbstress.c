/* tlbstress.c - no stale translation survives a page given back while
 * its process was off the CPU (K252, k252-rest-1; the PCIDs of K71),
 * for tlbstress-test.sh. Any 64-bit machine.
 *
 *   tlbstress PROCESSES ROUNDS
 *   tlbstress: process P: R rounds, N at the address just given up,
 *              M reads, 0 stale                        (each process)
 *   tlbstress: 6 processes x 3 readers x 1500 rounds: 0 stale reads
 *
 * A CPU keeps the translations it used, tagged with the address space
 * (a PCID on x86, an ASID elsewhere), across switches to other
 * processes: that is what tags are for. A shootdown interrupts only the
 * CPUs running the process's tables at that moment. So a CPU that read
 * a page of process P, then switched to another process (or to idle,
 * the kernel's own tables), may still hold P's translation of it when P
 * gives the page back and its frame goes to someone else - and must
 * forget it before it runs P again (spaces.rs: the generation).
 *
 * Each process: a mapper thread and three readers. Round by round the
 * mapper takes the page away from the readers (the slot set to NULL),
 * waits until each has seen that and parked, unmaps its decoy page and
 * the page, maps both again - the page most often at the address just
 * given up, which the count shows - writes marks in the decoy first and
 * the round's number in the page, and hands the page out again. Touched
 * first, the decoy takes the page's old frame (where frames go out last
 * freed first), so the page's frame is not its old one. A parked
 * reader yields (now and then sleeps), and four more processes do
 * nothing but yield, so that when the page goes the reader's CPU is
 * most often running another process - by switches, not halts: under a
 * hypervisor a halt may empty the TLB and hide what this looks for.
 * Back, the reader reads the page: a translation kept from before the
 * unmap shows the old frame - the decoy's marks, the last round's
 * number, or another process's page - never this round's number.
 * Several such processes at once, more threads than CPUs. */

#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <spawn.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

#define READERS 3
#define PAGE 4096
/* What a decoy page holds: never a round's number. */
#define DECOY 0xdec0de00dec0de00ul
#define MAX_PROCESSES 16
/* Processes that only yield: one per CPU of the test's machine. */
#define HOGS 4

static _Atomic(volatile unsigned long *) slot;
static atomic_ulong round_now;
static atomic_int parked;
/* Bumped each time the page is taken away: each reader parks once per. */
static atomic_ulong taken;
static atomic_int done;
static atomic_ulong stale;
static atomic_ulong reads;

static void *reader(void *arg)
{
    unsigned long me = (unsigned long)(uintptr_t)arg;
    unsigned long my_taking = 0, naps = 0;
    while (!atomic_load(&done)) {
        volatile unsigned long *page = atomic_load_explicit(&slot, memory_order_acquire);
        if (page == NULL) {
            unsigned long now_taking = atomic_load(&taken);
            if (now_taking != my_taking) {
                my_taking = now_taking;
                atomic_fetch_add(&parked, 1);
            }
            /* Off the CPU: another process's thread runs there (the
               hogs yield all the time) - or, now and then, the idle
               thread on the kernel's tables. Mostly by yields: a sleep
               halts the CPU, and under a hypervisor a halt may flush
               the TLB, hiding what this looks for. */
            if (++naps % 64 == 0)
                usleep(50 + 30 * me);
            else
                sched_yield();
            continue;
        }
        unsigned long now = atomic_load(&round_now);
        unsigned long first = page[0], second = page[1];
        if (first != now || second != ~now) {
            atomic_fetch_add(&stale, 1);
            printf("tlbstress: STALE: round %lu, reader %lu read %lu/%lx at %p\n", now, me, first, second, (void *)page);
        }
        atomic_fetch_add(&reads, 1);
        sched_yield();
    }
    return NULL;
}

static int process(unsigned long rounds)
{
    pthread_t threads[READERS];
    for (int i = 0; i < READERS; i++)
        if (pthread_create(&threads[i], NULL, reader, (void *)(uintptr_t)(i + 1)) != 0) {
            printf("tlbstress: pthread_create failed\n");
            return 2;
        }
    volatile unsigned long *page = NULL, *decoy = NULL;
    unsigned long same = 0;
    for (unsigned long r = 1; r <= rounds; r++) {
        /* Taken away: every reader must see NULL and park before the
           page goes. */
        atomic_store(&parked, 0);
        atomic_fetch_add(&taken, 1);
        atomic_store_explicit(&slot, NULL, memory_order_release);
        while (atomic_load(&parked) < READERS)
            sched_yield();
        /* Parked, they yield: give them time to be off their CPUs. */
        for (int i = 0; i < 8; i++)
            sched_yield();
        /* The decoy first, then the page: the page's frame is the one
           freed last. Both mapped again, the decoy touched first, so that
           (with frames handed out last-freed first) the decoy now has the
           page's old frame, and the page another: a translation kept from
           before reads the decoy's marks, never this round's number. */
        void *old = (void *)page;
        if (decoy != NULL)
            munmap((void *)decoy, PAGE);
        if (page != NULL)
            munmap((void *)page, PAGE);
        page = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        decoy = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if (page == MAP_FAILED || decoy == MAP_FAILED) {
            printf("tlbstress: mmap failed in round %lu\n", r);
            atomic_store(&done, 1);
            return 2;
        }
        same += (void *)page == old;
        decoy[0] = DECOY;
        decoy[1] = DECOY;
        page[0] = r;
        page[1] = ~r;
        atomic_store(&round_now, r);
        atomic_store_explicit(&slot, page, memory_order_release);
        /* Let them read it. */
        for (int i = 0; i < 4; i++)
            sched_yield();
    }
    atomic_store(&done, 1);
    for (int i = 0; i < READERS; i++)
        pthread_join(threads[i], NULL);
    printf("tlbstress: process %d: %lu rounds, %lu at the address just given up, %lu reads, %lu stale\n", (int)getpid(), rounds, same,
           atomic_load(&reads), atomic_load(&stale));
    return atomic_load(&stale) != 0;
}

/* A process that only yields, until it is killed: what a reader's CPU
   switches to while the reader is parked - another address space, with
   no halt in between. */
static int hog(void)
{
    for (;;)
        sched_yield();
}

int main(int argc, char **argv)
{
    if (argc == 3 && strcmp(argv[1], "one") == 0)
        return process(strtoul(argv[2], NULL, 10));
    if (argc == 2 && strcmp(argv[1], "hog") == 0)
        return hog();
    if (argc != 3) {
        printf("usage: tlbstress PROCESSES ROUNDS\n");
        return 2;
    }
    int count = atoi(argv[1]);
    if (count < 1 || count > MAX_PROCESSES) {
        printf("tlbstress: 1 to %d processes\n", MAX_PROCESSES);
        return 2;
    }
    pid_t pids[MAX_PROCESSES], hogs[HOGS];
    char *child[] = {"tlbstress", "one", argv[2], NULL};
    char *hog_args[] = {"tlbstress", "hog", NULL};
    for (int i = 0; i < HOGS; i++)
        if (posix_spawnp(&hogs[i], "tlbstress", NULL, NULL, hog_args, environ) != 0) {
            printf("tlbstress: posix_spawnp failed\n");
            return 2;
        }
    for (int i = 0; i < count; i++)
        if (posix_spawnp(&pids[i], "tlbstress", NULL, NULL, child, environ) != 0) {
            printf("tlbstress: posix_spawnp failed\n");
            return 2;
        }
    int failed = 0;
    for (int i = 0; i < count; i++) {
        int status = 0;
        if (waitpid(pids[i], &status, 0) != pids[i] || !WIFEXITED(status) || WEXITSTATUS(status) != 0)
            failed++;
    }
    for (int i = 0; i < HOGS; i++) {
        kill(hogs[i], SIGKILL);
        waitpid(hogs[i], NULL, 0);
    }
    if (failed) {
        printf("tlbstress: FAILED: %d of %d processes saw a stale page or did not end cleanly\n", failed, count);
        return 1;
    }
    printf("tlbstress: %d processes x %d readers x %s rounds: 0 stale reads\n", count, READERS, argv[2]);
    return 0;
}
