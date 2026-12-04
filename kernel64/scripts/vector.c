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
 *
 * Each thread fills all sixteen YMM registers - both halves - with
 * values of its own, then yields and checks them, again and again: with
 * more threads than CPUs each yield lets another thread run on the CPU,
 * with different values in the same registers. If a switch kept only
 * what fxsave keeps (x87 and the XMM halves), the upper halves would be
 * the other thread's. Then an asynchronous signal (SIGALRM) whose
 * handler fills the registers with its own values, while the code it
 * interrupted spins with its values in them: libc's signal entry must
 * keep the upper halves too. */

#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/time.h>
#include <unistd.h>

#define THREADS 8
#define ROUNDS 300
#define SIGNALS 20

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

__attribute__((target("avx"))) static void on_alarm(int signal)
{
    (void)signal;
    ymm_t theirs;
    pattern(&theirs, 999);
    load(&theirs);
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

int main(void)
{
    unsigned a, b, c, d;
    cpuid(1, &a, &b, &c, &d);
    int osxsave = (c >> 27) & 1, avx = (c >> 28) & 1;
    if (!osxsave || !avx) {
        printf("vector: no AVX here (OSXSAVE %d, AVX %d)\n", osxsave, avx);
        return 0;
    }
    unsigned lo, hi;
    __asm__ volatile("xgetbv" : "=a"(lo), "=d"(hi) : "c"(0));
    if ((lo & 6) != 6) {
        printf("vector: OSXSAVE and AVX, but XCR0 0x%x has no AVX\n", lo);
        return 1;
    }
    printf("vector: AVX on: XCR0 0x%x\n", lo);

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
    return 0;
}
