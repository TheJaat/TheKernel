/* The float-ABI note libc puts in every program (libc/src/imaged.rs,
 * ABI_NOTE): these test objects have no libc, so they carry their own.
 * It says which float ABI the libc a program was linked with has, and
 * imaged refuses to link a program or library of the other, or with no
 * note. imaged-test.sh gives TAAJ_HARD_FLOAT as a libc-linked program on
 * the same disk says it (chello's note): before hardfloat-1, libc's
 * Rust half is soft float while C code uses SSE, so the compiler's own
 * macros would not say what libc's note says. Without it, the macros. */
#if defined(TAAJ_HARD_FLOAT)
#elif defined(__SSE2__) || defined(__ARM_NEON)
#define TAAJ_HARD_FLOAT 1
#else
#define TAAJ_HARD_FLOAT 0
#endif
__attribute__((used, section(".note.taaj.abi"), aligned(4)))
static const struct { unsigned name_size, description_size, kind; char name[8]; unsigned abi; } taaj_abi_note = {
    8, 4, 1, "TheTaaJ", TAAJ_HARD_FLOAT,
};
