/* The CSUB of the timing programs: `tm a%()`. The BASIC program puts a request in the array and
 * finds the answer there. a[0] is what to do:
 *
 *   1 MEASURE  a[1] the kernel        a[2] p, or 0 for a buffer on the stack
 *              a[3] q                 a[4] the size of a walk in bytes, or 0
 *              a[5] the stride of a chase
 *              a[6] the passes over the size; with no size, the turns
 *              a[7] 1 to push everything out of the data cache first, 2 to read the block at p
 *                   into it after that, 0 to do neither
 *     answer   a[8] operations
 *              a[9] lowest         a[10] middle   a[11] highest    of the runs of N turns
 *              a[12] lowest        a[13] middle   a[14] highest    of the runs of 2N turns
 *              a[15] 0, or an error: 1 the stack is not in the DTCM, 2 a bad request
 *   2 READ     reads a[2] registers, the addresses from a[16] on, and puts each value in its
 *              address's place. a[3] CONTROL, a[4] the stack pointer.
 *
 * Each run is made with N turns and with 2N, sixteen times each. The figures are the cycles of
 * whole runs, unsigned, as the counter gives them; the middle one is the eighth of the sixteen.
 * What a[8] operations cost is a 2N figure less an N figure, which is left to whoever reads them.
 * Interrupts stay on. */
#include <stdint.h>

#define DEMCR   (*(volatile uint32_t *)0xE000EDFCu)
#define DWTCTRL (*(volatile uint32_t *)0xE0001000u)
#define CYCCNT  (*(volatile uint32_t *)0xE0001004u)
#define DWTLAR  (*(volatile uint32_t *)0xE0001FB0u)

#define REPEATS 16
#define LINE 32u
#define STACK_BUFFER 1024u
#define FLASH 0x08000000u
#define FLUSH_BYTES (256u * 1024u) /* sixteen times the data cache */

struct request {
    uint32_t p, q, size, groups, stride;
};

struct kernel {
    int32_t offset;
    uint32_t ops, bytes;
};

extern const struct kernel tm_table[] __attribute__((visibility("hidden")));

typedef void kernel_fn(uint32_t turns, const struct request *r);

static void read_lines(uint32_t at, uint32_t bytes)
{
    for (uint32_t i = 0; i < bytes; i += LINE) {
        (void)*(volatile uint32_t *)(uintptr_t)(at + i);
    }
}

/* The barriers keep the stores of what came before out of the time and those of the loop in it. */
__attribute__((noinline)) static uint32_t timed(kernel_fn *k, uint32_t turns, const struct request *r)
{
    uint32_t start;

    __asm__ volatile("dsb\n\tisb" ::: "memory");
    start = CYCCNT;
    k(turns, r);
    __asm__ volatile("dsb" ::: "memory");
    return CYCCNT - start;
}

static void insert(uint32_t *sorted, int n, uint32_t v)
{
    for (; n > 0 && sorted[n - 1] > v; n--) {
        sorted[n] = sorted[n - 1];
    }
    sorted[n] = v;
}

static int measure(long long *a)
{
    const struct kernel *row = &tm_table[a[1]];
    kernel_fn *k = (kernel_fn *)(((uintptr_t)tm_table + (uint32_t)row->offset) | 1u);
    uint32_t once[REPEATS], twice[REPEATS];
    uint8_t buffer[STACK_BUFFER + LINE];
    struct request r = {(uint32_t)a[2], (uint32_t)a[3], (uint32_t)a[4], 0, (uint32_t)a[5]};
    uint32_t turns = (uint32_t)a[6];
    uint32_t group = row->bytes ? row->bytes : 4 * r.stride;

    if (r.p == 0 && r.size != 0) {
        r.p = ((uint32_t)(uintptr_t)buffer + LINE - 1) & ~(LINE - 1);
        if (r.p >> 17 != 0x20000000u >> 17) {
            return 1;
        }
        if (r.size > STACK_BUFFER) {
            return 2;
        }
    }
    if (r.size != 0) {
        if ((r.p | r.q) % LINE != 0 || r.stride % 4 != 0 || group == 0 || r.size % group != 0) {
            return 2;
        }
        r.groups = r.size / group;
        turns *= r.groups;
    }
    if (turns == 0) {
        return 2;
    }
    if (a[7] != 0) {
        read_lines(FLASH, FLUSH_BYTES);
    }
    if (a[7] == 2) {
        read_lines(r.p, r.size);
    }
    for (int i = 0; i < REPEATS; i++) {
        insert(once, i, timed(k, turns, &r));
        insert(twice, i, timed(k, 2 * turns, &r));
    }
    a[8] = (long long)turns * row->ops;
    a[9] = once[0];
    a[10] = once[REPEATS / 2 - 1];
    a[11] = once[REPEATS - 1];
    a[12] = twice[0];
    a[13] = twice[REPEATS / 2 - 1];
    a[14] = twice[REPEATS - 1];
    return 0;
}

__attribute__((section(".text.main"))) void main(long long *a)
{
    if (a[0] == 1) {
        uint32_t demcr = DEMCR, ctrl;

        DEMCR = demcr | 1u << 24; /* TRCENA, without which the counter cannot be reached */
        DWTLAR = 0xC5ACCE55u;
        ctrl = DWTCTRL;
        DWTCTRL = ctrl | 1u;
        a[15] = measure(a);
        DWTCTRL = ctrl;
        DEMCR = demcr;
    } else if (a[0] == 2) {
        uint32_t control, sp;

        __asm__("mrs %0, control" : "=r"(control));
        __asm__("mov %0, sp" : "=r"(sp));
        a[3] = control;
        a[4] = sp;
        for (int i = 0; i < a[2]; i++) {
            a[16 + i] = *(volatile uint32_t *)(uintptr_t)a[16 + i];
        }
    }
}
