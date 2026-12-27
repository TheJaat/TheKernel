/* vector.c - the vector registers kept per thread (sched-6: XSAVE),
 * for vector-test.sh. x86_64 only.
 *
 *   vector: no AVX here (OSXSAVE 0, AVX 0)       a CPU without it: nothing
 *                                                 to check, and AVX must
 *                                                 not be offered either
 *   vector: AVX on: XCR0 0x7
 *   vector: threads: 8 threads x 300 switches, every YMM register kept
 *   vector: signals: 20 handlers that used AVX, the interrupted code's
 *           YMM registers kept
 *   vector: mixed (AVX): 8 threads x 400 rounds (yield, sleep,
 *           preempted, 20 yields), N signals in them, YMM MXCSR FCW kept
 *   vector: mixed (SSE): ... XMM MXCSR FCW kept    on a CPU without AVX
 *   vector: bases: 8 threads x 300 rounds, each its own GS base (the
 *           kernel's half too) and FS base kept    with FSGSBASE (K252)
 *   vector: exec: the GS base 0 after an exec (0x... before)
 *                                                 with it: set, then the
 *                                                 program again, by exec
 *   vector: FSGSBASE off (AT_HWCAP2 0x0)          without it
 *
 * Each thread fills all sixteen YMM registers - both halves - with
 * values of its own, then yields and checks them, again and again: with
 * more threads than CPUs each yield lets another thread run on the CPU,
 * with different values in the same registers. If a switch kept only
 * what fxsave keeps (x87 and the XMM halves), the upper halves would be
 * the other thread's. Then an asynchronous signal (SIGALRM) whose
 * handler fills the registers with its own values, while the code it
 * interrupted spins with its values in them: libc's signal entry must
 * keep the upper halves too.
 *
 * Then the mixed phase (k254-fpu-2): since k254-fpu-1 each thread's
 * registers are in a block of its own, saved by XSAVEOPT, which writes
 * only the parts changed since the block was loaded on that CPU - right
 * only if nothing else writes the block and every CPU loads it before it
 * saves to it. So 8 threads, on 4 CPUs, each with its own values in all
 * sixteen vector registers, MXCSR (its rounding) and the x87 control
 * word, held across a yield, a sleep of one tick (another CPU may take
 * the thread when it wakes), or a spin long enough to be preempted by
 * the tick - while SIGALRM comes every 2 ms to whichever of them runs,
 * its handler putting its own values in all of them. Any mix-up of two
 * threads' blocks, a save skipped that should not have been, or a load
 * missed, shows as another thread's or the handler's values. On a CPU
 * without AVX the same with the XMM registers (FXSAVE's path). */

#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/time.h>
#include <unistd.h>

#define THREADS 8
#define ROUNDS 300
#define SIGNALS 20
#define MIXED_ROUNDS 400
/* About 0.1-1 ms on KVM: often enough cut by the tick. */
#define MIXED_SPINS 300000
#define YIELDS_IN_A_ROW 20

static void cpuid(unsigned leaf, unsigned *a, unsigned *b, unsigned *c, unsigned *d)
{
    __asm__ volatile("cpuid" : "=a"(*a), "=b"(*b), "=c"(*c), "=d"(*d) : "a"(leaf), "c"(0));
}

/* 16 registers x 32 bytes. */
typedef struct {
    _Alignas(32) uint8_t bytes[16][32];
} ymm_t;

static void pattern(ymm_t *v, unsigned seed)
{
    for (int r = 0; r < 16; r++)
        for (int i = 0; i < 32; i++)
            v->bytes[r][i] = (uint8_t)(seed * 131 + r * 17 + i * 3 + (i >= 16 ? 0x55 : 0));
}

__attribute__((target("avx"))) static void load(const ymm_t *v)
{
    __asm__ volatile("vmovdqa 0(%0), %%ymm0\n vmovdqa 32(%0), %%ymm1\n vmovdqa 64(%0), %%ymm2\n vmovdqa 96(%0), %%ymm3\n"
                     "vmovdqa 128(%0), %%ymm4\n vmovdqa 160(%0), %%ymm5\n vmovdqa 192(%0), %%ymm6\n vmovdqa 224(%0), %%ymm7\n"
                     "vmovdqa 256(%0), %%ymm8\n vmovdqa 288(%0), %%ymm9\n vmovdqa 320(%0), %%ymm10\n vmovdqa 352(%0), %%ymm11\n"
                     "vmovdqa 384(%0), %%ymm12\n vmovdqa 416(%0), %%ymm13\n vmovdqa 448(%0), %%ymm14\n vmovdqa 480(%0), %%ymm15\n"
                     :
                     : "r"(v->bytes)
                     : "memory", "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7", "xmm8", "xmm9", "xmm10",
                       "xmm11", "xmm12", "xmm13", "xmm14", "xmm15");
}

/* Fills the registers, makes the system call `number` with the
 * registers held (no C call between: the calling convention lets a
 * call change them), and stores what they hold after. */
__attribute__((target("avx"))) static void across_call(const ymm_t *in, ymm_t *out, long number)
{
    long result;
    __asm__ volatile("vmovdqa 0(%2), %%ymm0\n vmovdqa 32(%2), %%ymm1\n vmovdqa 64(%2), %%ymm2\n vmovdqa 96(%2), %%ymm3\n"
                     "vmovdqa 128(%2), %%ymm4\n vmovdqa 160(%2), %%ymm5\n vmovdqa 192(%2), %%ymm6\n vmovdqa 224(%2), %%ymm7\n"
                     "vmovdqa 256(%2), %%ymm8\n vmovdqa 288(%2), %%ymm9\n vmovdqa 320(%2), %%ymm10\n vmovdqa 352(%2), %%ymm11\n"
                     "vmovdqa 384(%2), %%ymm12\n vmovdqa 416(%2), %%ymm13\n vmovdqa 448(%2), %%ymm14\n vmovdqa 480(%2), %%ymm15\n"
                     "syscall\n"
                     "vmovdqa %%ymm0, 0(%3)\n vmovdqa %%ymm1, 32(%3)\n vmovdqa %%ymm2, 64(%3)\n vmovdqa %%ymm3, 96(%3)\n"
                     "vmovdqa %%ymm4, 128(%3)\n vmovdqa %%ymm5, 160(%3)\n vmovdqa %%ymm6, 192(%3)\n vmovdqa %%ymm7, 224(%3)\n"
                     "vmovdqa %%ymm8, 256(%3)\n vmovdqa %%ymm9, 288(%3)\n vmovdqa %%ymm10, 320(%3)\n vmovdqa %%ymm11, 352(%3)\n"
                     "vmovdqa %%ymm12, 384(%3)\n vmovdqa %%ymm13, 416(%3)\n vmovdqa %%ymm14, 448(%3)\n vmovdqa %%ymm15, 480(%3)\n"
                     : "=a"(result)
                     : "a"(number), "r"(in->bytes), "r"(out->bytes)
                     : "rcx", "r11", "memory", "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7", "xmm8",
                       "xmm9", "xmm10", "xmm11", "xmm12", "xmm13", "xmm14", "xmm15");
    (void)result;
}

static int differ(const ymm_t *a, const ymm_t *b, const char *who)
{
    for (int r = 0; r < 16; r++)
        if (memcmp(a->bytes[r], b->bytes[r], 32) != 0) {
            int upper = memcmp(a->bytes[r], b->bytes[r], 16) == 0;
            printf("vector: %s: ymm%d changed (%s)\n", who, r, upper ? "its upper half" : "its lower half");
            return 1;
        }
    return 0;
}

/* abi::call's YIELD: the system call that lets another thread run. */
#define CALL_YIELD 2

static int failures;

static void *thread(void *argument)
{
    unsigned seed = (unsigned)(uintptr_t)argument;
    ymm_t mine, after;
    pattern(&mine, seed);
    for (int i = 0; i < ROUNDS; i++) {
        across_call(&mine, &after, CALL_YIELD);
        if (differ(&mine, &after, "threads")) {
            __atomic_fetch_add(&failures, 1, __ATOMIC_SEQ_CST);
            break;
        }
    }
    return NULL;
}

static volatile sig_atomic_t handled;

static int have_avx;
/* Set in each mixed-phase worker: a handler that runs on one counts in
 * `in_workers`. */
static _Thread_local int worker;
static int in_workers;

/* Not built for AVX itself (on a CPU without it the compiler's own VEX
 * code in it would be an invalid opcode): only `load` is. */
static void on_alarm(int signal)
{
    (void)signal;
    ymm_t theirs;
    pattern(&theirs, 999);
    if (have_avx)
        load(&theirs);
    else
        __asm__ volatile("movdqa 0(%0), %%xmm0\n movdqa 32(%0), %%xmm5\n movdqa 64(%0), %%xmm15\n" : : "r"(theirs.bytes) : "xmm0", "xmm5", "xmm15");
    /* Round toward zero, and the x87's to single precision: not what
     * any worker sets. */
    uint32_t csr = 0x1F80 | (3u << 13);
    uint16_t fcw = 0x007F;
    __asm__ volatile("ldmxcsr %0\n fldcw %1" : : "m"(csr), "m"(fcw));
    if (worker)
        __atomic_fetch_add(&in_workers, 1, __ATOMIC_SEQ_CST);
    handled++;
}

/* The interrupted code: its values in the registers, spinning until a
 * handler has run (`handled` moved past `before`), then what they hold
 * - one asm, so that nothing of the compiler's comes between. */
__attribute__((target("avx"))) static int spin_until_handled(const ymm_t *in, ymm_t *out, int before)
{
    long spins = 0;
    __asm__ volatile("vmovdqa 0(%2), %%ymm0\n vmovdqa 32(%2), %%ymm1\n vmovdqa 64(%2), %%ymm2\n vmovdqa 96(%2), %%ymm3\n"
                     "vmovdqa 128(%2), %%ymm4\n vmovdqa 160(%2), %%ymm5\n vmovdqa 192(%2), %%ymm6\n vmovdqa 224(%2), %%ymm7\n"
                     "vmovdqa 256(%2), %%ymm8\n vmovdqa 288(%2), %%ymm9\n vmovdqa 320(%2), %%ymm10\n vmovdqa 352(%2), %%ymm11\n"
                     "vmovdqa 384(%2), %%ymm12\n vmovdqa 416(%2), %%ymm13\n vmovdqa 448(%2), %%ymm14\n vmovdqa 480(%2), %%ymm15\n"
                     "1: cmpl %4, %5\n jne 2f\n incq %0\n cmpq $2000000000, %0\n jb 1b\n2:\n"
                     "vmovdqa %%ymm0, 0(%3)\n vmovdqa %%ymm1, 32(%3)\n vmovdqa %%ymm2, 64(%3)\n vmovdqa %%ymm3, 96(%3)\n"
                     "vmovdqa %%ymm4, 128(%3)\n vmovdqa %%ymm5, 160(%3)\n vmovdqa %%ymm6, 192(%3)\n vmovdqa %%ymm7, 224(%3)\n"
                     "vmovdqa %%ymm8, 256(%3)\n vmovdqa %%ymm9, 288(%3)\n vmovdqa %%ymm10, 320(%3)\n vmovdqa %%ymm11, 352(%3)\n"
                     "vmovdqa %%ymm12, 384(%3)\n vmovdqa %%ymm13, 416(%3)\n vmovdqa %%ymm14, 448(%3)\n vmovdqa %%ymm15, 480(%3)\n"
                     : "+r"(spins), "=m"(*out)
                     : "r"(in->bytes), "r"(out->bytes), "r"(before), "m"(handled)
                     : "cc", "memory", "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7", "xmm8", "xmm9",
                       "xmm10", "xmm11", "xmm12", "xmm13", "xmm14", "xmm15");
    return handled != before;
}

/* The mixed phase's registers in and out: MXCSR and FCW in, the same
 * out, and how long to spin. */
typedef struct {
    uint32_t mxcsr_in, fcw_in, mxcsr_out, fcw_out, spins;
} csr_t;

#define LOAD_YMM(p) "vmovdqa 0(" p "), %%ymm0\n vmovdqa 32(" p "), %%ymm1\n vmovdqa 64(" p "), %%ymm2\n vmovdqa 96(" p "), %%ymm3\n" \
    "vmovdqa 128(" p "), %%ymm4\n vmovdqa 160(" p "), %%ymm5\n vmovdqa 192(" p "), %%ymm6\n vmovdqa 224(" p "), %%ymm7\n" \
    "vmovdqa 256(" p "), %%ymm8\n vmovdqa 288(" p "), %%ymm9\n vmovdqa 320(" p "), %%ymm10\n vmovdqa 352(" p "), %%ymm11\n" \
    "vmovdqa 384(" p "), %%ymm12\n vmovdqa 416(" p "), %%ymm13\n vmovdqa 448(" p "), %%ymm14\n vmovdqa 480(" p "), %%ymm15\n"
#define STORE_YMM(p) "vmovdqa %%ymm0, 0(" p ")\n vmovdqa %%ymm1, 32(" p ")\n vmovdqa %%ymm2, 64(" p ")\n vmovdqa %%ymm3, 96(" p ")\n" \
    "vmovdqa %%ymm4, 128(" p ")\n vmovdqa %%ymm5, 160(" p ")\n vmovdqa %%ymm6, 192(" p ")\n vmovdqa %%ymm7, 224(" p ")\n" \
    "vmovdqa %%ymm8, 256(" p ")\n vmovdqa %%ymm9, 288(" p ")\n vmovdqa %%ymm10, 320(" p ")\n vmovdqa %%ymm11, 352(" p ")\n" \
    "vmovdqa %%ymm12, 384(" p ")\n vmovdqa %%ymm13, 416(" p ")\n vmovdqa %%ymm14, 448(" p ")\n vmovdqa %%ymm15, 480(" p ")\n"
/* SSE only: the XMM registers, each 32-byte row's lower half. */
#define LOAD_XMM(p) "movdqa 0(" p "), %%xmm0\n movdqa 32(" p "), %%xmm1\n movdqa 64(" p "), %%xmm2\n movdqa 96(" p "), %%xmm3\n" \
    "movdqa 128(" p "), %%xmm4\n movdqa 160(" p "), %%xmm5\n movdqa 192(" p "), %%xmm6\n movdqa 224(" p "), %%xmm7\n" \
    "movdqa 256(" p "), %%xmm8\n movdqa 288(" p "), %%xmm9\n movdqa 320(" p "), %%xmm10\n movdqa 352(" p "), %%xmm11\n" \
    "movdqa 384(" p "), %%xmm12\n movdqa 416(" p "), %%xmm13\n movdqa 448(" p "), %%xmm14\n movdqa 480(" p "), %%xmm15\n"
#define STORE_XMM(p) "movdqa %%xmm0, 0(" p ")\n movdqa %%xmm1, 32(" p ")\n movdqa %%xmm2, 64(" p ")\n movdqa %%xmm3, 96(" p ")\n" \
    "movdqa %%xmm4, 128(" p ")\n movdqa %%xmm5, 160(" p ")\n movdqa %%xmm6, 192(" p ")\n movdqa %%xmm7, 224(" p ")\n" \
    "movdqa %%xmm8, 256(" p ")\n movdqa %%xmm9, 288(" p ")\n movdqa %%xmm10, 320(" p ")\n movdqa %%xmm11, 352(" p ")\n" \
    "movdqa %%xmm12, 384(" p ")\n movdqa %%xmm13, 416(" p ")\n movdqa %%xmm14, 448(" p ")\n movdqa %%xmm15, 480(" p ")\n"
/* Loads the registers, MXCSR and FCW; makes system call `number` with
 * argument `argument` (rdi), or spins `c->spins` times if `number` is
 * -1, or yields `c->spins` times in a row if it is -2; stores what they all hold after - one asm, nothing of the
 * compiler's in between. The pointers stay in registers a system call
 * keeps (every argument register is listed as clobbered). */
#define ACROSS_BODY(LOAD, STORE) \
    __asm__ volatile(LOAD("%1") \
                     "ldmxcsr 0(%3)\n fldcw 4(%3)\n" \
                     "cmp $-2, %0\n jne 4f\n" \
                     "5: mov $2, %%eax\n syscall\n decl 16(%3)\n jnz 5b\n jmp 3f\n" \
                     "4: cmp $-1, %0\n jne 1f\n" \
                     "mov 16(%3), %%r8d\n 2: dec %%r8d\n jnz 2b\n jmp 3f\n" \
                     "1: mov %4, %%rdi\n syscall\n" \
                     "3:\n" STORE("%2") \
                     "stmxcsr 8(%3)\n fnstcw 12(%3)\n" \
                     : "+a"(number) \
                     : "r"(in->bytes), "r"(out->bytes), "r"(c), "r"(argument) \
                     : "rcx", "r11", "rdi", "rsi", "rdx", "r8", "r9", "r10", "cc", "memory", \
                       "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7", "xmm8", "xmm9", \
                       "xmm10", "xmm11", "xmm12", "xmm13", "xmm14", "xmm15")

__attribute__((target("avx"))) static void across_avx(const ymm_t *in, ymm_t *out, csr_t *c, long number, long argument)
{
    ACROSS_BODY(LOAD_YMM, STORE_YMM);
}

static void across_sse(const ymm_t *in, ymm_t *out, csr_t *c, long number, long argument)
{
    ACROSS_BODY(LOAD_XMM, STORE_XMM);
}

/* abi::call's SLEEP: sleep(ticks). */
#define CALL_SLEEP 3

static int mixed_failures;

static void *mixed_thread(void *argument)
{
    unsigned seed = (unsigned)(uintptr_t)argument;
    worker = 1;
    sigset_t alarm;
    sigemptyset(&alarm);
    sigaddset(&alarm, SIGALRM);
    pthread_sigmask(SIG_UNBLOCK, &alarm, NULL);
    ymm_t mine, after;
    pattern(&mine, 100 + seed);
    if (!have_avx) /* the upper halves are not compared: only XMM */
        for (int r = 0; r < 16; r++)
            memset(mine.bytes[r] + 16, 0, 16);
    for (int i = 0; i < MIXED_ROUNDS; i++) {
        /* Each thread its own rounding (MXCSR bits 13-14) and x87
         * precision and rounding (FCW bits 8-11), never the handler's. */
        csr_t c = {
            .mxcsr_in = 0x1F80 | (((seed + i) % 3) << 13),
            .fcw_in = 0x037F ^ ((((seed + i) % 3) + 1) << 10),
            .spins = MIXED_SPINS,
        };
        long number;
        switch ((seed + i) % 4) {
        case 0: number = CALL_YIELD; break;
        case 1: number = CALL_SLEEP; break;
        case 2: number = -1; break;
        default:
            /* 20 yields with nothing changed between them: each arrival
             * loads the block and the next leaving saves it with no
             * register written since, so XSAVEOPT writes no part - the
             * block must still hold them (a hand-made writer of the
             * block after the load was seen by this, and only now and
             * then by the others: a tick's exit to the hypervisor
             * between load and save makes the save write everything). */
            number = -2;
            c.spins = YIELDS_IN_A_ROW;
            break;
        }
        memset(&after, 0, sizeof after);
        if (have_avx)
            across_avx(&mine, &after, &c, number, 1);
        else
            across_sse(&mine, &after, &c, number, 1);
        int bad = differ(&mine, &after, have_avx ? "mixed (AVX)" : "mixed (SSE)");
        if (!bad && (c.mxcsr_out & 0xFFBF) != c.mxcsr_in) { /* bit 6 (DAZ) aside */
            printf("vector: mixed: MXCSR 0x%x, not the thread's 0x%x\n", c.mxcsr_out, c.mxcsr_in);
            bad = 1;
        }
        if (!bad && (c.fcw_out & 0x1F3F) != (c.fcw_in & 0x1F3F)) {
            printf("vector: mixed: FCW 0x%x, not the thread's 0x%x\n", c.fcw_out, c.fcw_in);
            bad = 1;
        }
        if (bad) {
            printf("vector: mixed: thread %u, round %d (%s)\n", seed, i,
                   number == CALL_YIELD ? "yield" : number == CALL_SLEEP ? "sleep" : number == -1 ? "preempted" : "20 yields");
            __atomic_fetch_add(&mixed_failures, 1, __ATOMIC_SEQ_CST);
            break;
        }
    }
    return NULL;
}

/* The mixed phase: 0 if every thread kept its registers. */
static int mixed(void)
{
    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = on_alarm;
    sigaction(SIGALRM, &action, NULL);
    /* Blocked here, so that the alarm goes to the workers (each
     * unblocks it), not to this thread waiting in pthread_join. */
    sigset_t alarm;
    sigemptyset(&alarm);
    sigaddset(&alarm, SIGALRM);
    pthread_sigmask(SIG_BLOCK, &alarm, NULL);
    struct itimerval every = {{0, 2000}, {0, 2000}};
    setitimer(ITIMER_REAL, &every, NULL);
    pthread_t threads[THREADS];
    for (int i = 0; i < THREADS; i++)
        if (pthread_create(&threads[i], NULL, mixed_thread, (void *)(uintptr_t)(i + 1)) != 0) {
            printf("vector: pthread_create failed\n");
            return 1;
        }
    for (int i = 0; i < THREADS; i++)
        pthread_join(threads[i], NULL);
    struct itimerval off = {{0, 0}, {0, 0}};
    setitimer(ITIMER_REAL, &off, NULL);
    pthread_sigmask(SIG_UNBLOCK, &alarm, NULL);
    if (mixed_failures)
        return 1;
    int signals = __atomic_load_n(&in_workers, __ATOMIC_SEQ_CST);
    if (signals == 0) {
        printf("vector: mixed: no SIGALRM ran in a worker\n");
        return 1;
    }
    printf("vector: mixed (%s): %d threads x %d rounds (yield, sleep, preempted, 20 yields), %d signals in them, %s MXCSR FCW kept\n",
           have_avx ? "AVX" : "SSE", THREADS, MIXED_ROUNDS, signals, have_avx ? "YMM" : "XMM");
    return 0;
}

/* FSGSBASE (K252, k252-rest-1): where the kernel turned it on (AT_HWCAP2
 * bit 1), each thread sets its own GS base - in its own half, then in
 * the kernel's - and for a stretch of spinning its own FS base too, and
 * checks them after yields, short sleeps (another CPU may take it) and
 * spins long enough for the tick to cut. The switch must keep both per
 * thread; and a GS base in the kernel's half must never be taken for
 * the kernel's by any way into the kernel (every one of these yields,
 * sleeps and ticks is one). FS is changed only while nothing of libc's
 * runs (its thread block is found through FS), and put back. */
#define BASE_ROUNDS 300

__attribute__((no_stack_protector)) static unsigned long rd_fs(void)
{
    unsigned long v;
    __asm__ volatile("rdfsbase %0" : "=r"(v));
    return v;
}

static unsigned long rd_gs(void)
{
    unsigned long v;
    __asm__ volatile("rdgsbase %0" : "=r"(v));
    return v;
}

__attribute__((no_stack_protector)) static void wr_fs(unsigned long v)
{
    __asm__ volatile("wrfsbase %0" : : "r"(v) : "memory");
}

static void wr_gs(unsigned long v)
{
    __asm__ volatile("wrgsbase %0" : : "r"(v) : "memory");
}

static volatile int base_failures;

/* Spins about as long as MIXED_SPINS; false if FS's base was not `fs`
   at any look. No call, no TLS, no stack guard (it is read through FS):
   FS may be anything here. */
__attribute__((no_stack_protector)) static int spin_keeping_fs(unsigned long fs)
{
    int kept = 1;
    for (volatile long i = 0; i < MIXED_SPINS; i++)
        if ((i & 1023) == 0 && rd_fs() != fs)
            kept = 0;
    return kept;
}

static void *base_thread(void *arg)
{
    unsigned long n = (unsigned long)(uintptr_t)arg;
    unsigned long fs = rd_fs();
    unsigned long user_gs = 0x100000000ul * n + 0x5000 * n;
    unsigned long kernel_gs = 0xffff800000000000ul + 0x1000 * n;
    for (int r = 0; r < BASE_ROUNDS; r++) {
        unsigned long gs = r < BASE_ROUNDS / 2 ? user_gs : kernel_gs;
        wr_gs(gs);
        switch (r % 4) {
        case 0:
            sched_yield();
            break;
        case 1:
            usleep(1000);
            break;
        case 2: {
            unsigned long other = fs + 0x10000 * n;
            wr_fs(other);
            int kept = spin_keeping_fs(other);
            wr_fs(fs);
            if (!kept) {
                printf("vector: bases: thread %lu round %d: its own FS base not kept\n", n, r);
                base_failures++;
            }
            break;
        }
        default:
            for (int y = 0; y < YIELDS_IN_A_ROW; y++)
                sched_yield();
        }
        unsigned long now_gs = rd_gs(), now_fs = rd_fs();
        if (now_gs != gs || now_fs != fs) {
            wr_gs(0);
            printf("vector: bases: thread %lu round %d: GS 0x%lx, not 0x%lx; FS 0x%lx, not 0x%lx\n", n, r, now_gs, gs, now_fs, fs);
            base_failures++;
            return NULL;
        }
    }
    wr_gs(0);
    return NULL;
}

static int bases(void)
{
    unsigned long hwcap2 = getauxval(AT_HWCAP2);
    if (!(hwcap2 & 2)) {
        printf("vector: FSGSBASE off (AT_HWCAP2 0x%lx)\n", hwcap2);
        return 0;
    }
    pthread_t threads[THREADS];
    for (int i = 0; i < THREADS; i++)
        if (pthread_create(&threads[i], NULL, base_thread, (void *)(uintptr_t)(i + 1)) != 0) {
            printf("vector: bases: pthread_create failed\n");
            return 1;
        }
    for (int i = 0; i < THREADS; i++)
        pthread_join(threads[i], NULL);
    if (base_failures || rd_gs() != 0)
        return 1;
    printf("vector: bases: %d threads x %d rounds, each its own GS base (the kernel's half too) and FS base kept\n", THREADS, BASE_ROUNDS);
    return 0;
}

/* The GS base a program set does not outlive its exec (K252): the new
   image starts with 0, as on Linux. Set to a kernel-half value here,
   then this program again, which checks it (`after_exec`). */
#define BEFORE_EXEC 0xffff800000007000ul
static int exec_with_gs(char *self)
{
    char *again[] = {self, "gs-after-exec", NULL};
    fflush(stdout);
    wr_gs(BEFORE_EXEC);
    /* As the shell found it - in its directory, not on PATH - else PATH. */
    execv(self, again);
    int first = errno;
    execvp(self, again);
    int second = errno;
    wr_gs(0);
    printf("vector: exec: %s refused: execv errno %d, execvp errno %d\n", self, first, second);
    return 1;
}

static int after_exec(void)
{
    unsigned long gs = rd_gs();
    if (gs != 0) {
        printf("vector: exec: the GS base came through the exec: 0x%lx\n", gs);
        return 1;
    }
    printf("vector: exec: the GS base 0 after an exec (0x%lx before)\n", BEFORE_EXEC);
    return 0;
}

int main(int argc, char **argv)
{
    if (argc == 2 && strcmp(argv[1], "gs-after-exec") == 0) {
        if (after_exec() != 0)
            return 1;
    } else {
        if (bases() != 0)
            return 1;
        if ((getauxval(AT_HWCAP2) & 2) && argc >= 1)
            return exec_with_gs(argv[0]);
    }
    unsigned a, b, c, d;
    cpuid(1, &a, &b, &c, &d);
    int osxsave = (c >> 27) & 1, avx = (c >> 28) & 1;
    if (!osxsave || !avx) {
        printf("vector: no AVX here (OSXSAVE %d, AVX %d)\n", osxsave, avx);
        return mixed();
    }
    unsigned lo, hi;
    __asm__ volatile("xgetbv" : "=a"(lo), "=d"(hi) : "c"(0));
    if ((lo & 6) != 6) {
        printf("vector: OSXSAVE and AVX, but XCR0 0x%x has no AVX\n", lo);
        return 1;
    }
    printf("vector: AVX on: XCR0 0x%x\n", lo);
    have_avx = 1; /* the handler and the mixed phase use AVX */

    pthread_t threads[THREADS];
    for (int i = 0; i < THREADS; i++)
        if (pthread_create(&threads[i], NULL, thread, (void *)(uintptr_t)(i + 1)) != 0) {
            printf("vector: pthread_create failed\n");
            return 1;
        }
    for (int i = 0; i < THREADS; i++)
        pthread_join(threads[i], NULL);
    if (failures)
        return 1;
    printf("vector: threads: %d threads x %d switches, every YMM register kept\n", THREADS, ROUNDS);

    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = on_alarm;
    sigaction(SIGALRM, &action, NULL);
    struct itimerval every = {{0, 20000}, {0, 20000}};
    setitimer(ITIMER_REAL, &every, NULL);
    for (int i = 0; i < SIGNALS; i++) {
        ymm_t mine, after;
        pattern(&mine, 500 + i);
        if (!spin_until_handled(&mine, &after, handled)) {
            printf("vector: signals: no SIGALRM came\n");
            return 1;
        }
        if (differ(&mine, &after, "signals"))
            return 1;
    }
    struct itimerval off = {{0, 0}, {0, 0}};
    setitimer(ITIMER_REAL, &off, NULL);
    printf("vector: signals: %d handlers that used AVX, the interrupted code's YMM registers kept\n", SIGNALS);
    return mixed();
}
