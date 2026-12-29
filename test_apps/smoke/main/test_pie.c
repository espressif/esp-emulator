/*
 * SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
 *
 * SPDX-License-Identifier: Apache-2.0
 */

/*
 * PIE (ESP32-P4, ESP32-S31): a few cases per instruction, each checked
 * against what silicon produced. With sdkconfig.pie_full, the full case set
 * instead, printed for the board-vs-emulator differential test.
 */
#include "test_smoke.h"

#if EMU_TEST_PIE
#include "pie/pie.h"

#if CONFIG_EMU_TEST_PIE_FULL
/* --------------- PIE, full set ---------------
 * The board-vs-emulator differential test (tools/internal/pie/silicon): print
 * one line of hashes per case for compare.py; the cases gen.py --dump lists
 * also print their whole state. */

static void print_hex(const char *tag, const void *p, size_t n)
{
    const uint8_t *b = p;
    printf("D %s ", tag);
    for (size_t i = 0; i < n; i++) {
        printf("%02x", b[i]);
    }
    printf("\n");
}

static void dump_state(int i, const pie_state_t *st)
{
    printf("D %d begin\n", i);
    for (int q = 0; q < 8; q++) {
        char tag[4] = {'q', (char)('0' + q), 0};
        print_hex(tag, st->q[q], 16);
    }
    print_hex("qacc", st->qacc, 64);
    print_hex("xacc", &st->xacc, 8);
    printf("D ctrl sar=%" PRIu32 " sar_bytes=%" PRIu32 " cfg=0x%" PRIx32 " fft_bw=%" PRIu32 "\n",
           st->sar, st->sar_bytes, st->cfg, st->fft_bw);
    print_hex("x", st->x, sizeof(st->x));
    print_hex("ua", st->ua, 16);
    print_hex("mem", st->mem, PIE_MEM_SIZE);
}

static bool in_dump_list(int i)
{
    for (int k = 0; k < pie_n_dump; k++) {
        if (pie_dump[k] == i) {
            return true;
        }
    }
    return false;
}

void pie_print_all(void)
{
    static pie_state_t st;

    /* Take PIE ownership for this task with interrupts on: the first PIE
     * instruction traps into the lazy coprocessor enable. */
    __asm__ volatile("esp.zero.q q0");

    printf("PIE_BEGIN %d\n", pie_n_cases);
    for (int i = 0; i < pie_n_cases; i++) {
        uint32_t h[PIE_N_HASH];
        pie_run_case(&st, &pie_cases[i], h);
        printf("R %d %s T%" PRIx32 " %08" PRIx32 " %08" PRIx32 " %08" PRIx32 " %08" PRIx32
               " %08" PRIx32 " %08" PRIx32 " %08" PRIx32 "\n", i, pie_cases[i].name,
               h[PIE_H_TRAP], h[PIE_H_Q], h[PIE_H_QACC], h[PIE_H_XACC], h[PIE_H_CTRL],
               h[PIE_H_GPR], h[PIE_H_UA], h[PIE_H_MEM]);
        if (in_dump_list(i)) {
            dump_state(i, &st);
        }
        /* let the idle task feed the task watchdog */
        if (i % 64 == 63) {
            vTaskDelay(1);
        }
    }
    register uint32_t cfg __asm__("a0") = 0;
    __asm__ volatile("esp.movx.w.cfg %0" :: "r"(cfg));
    printf("PIE_DONE %d\n", pie_n_cases);
}

#else

/* --------------- PIE ---------------
 * Each case loads a random PIE state, runs one instruction and compares the
 * trap cause and per-component hashes with an ESP32-S31 board's. The cases
 * are the smoke subset of tools/internal/pie/silicon, which generates them
 * and records the expected hashes (gen.py --expect). */

static const char *const k_pie_part[PIE_N_HASH] = {
    "trap", "q", "qacc", "xacc", "ctrl", "gpr", "ua", "mem",
};

bool test_pie(void)
{
    static pie_state_t st;
    uint32_t h[PIE_N_HASH];
    int bad = 0;

    /* Take PIE ownership for this task with interrupts on: the first PIE
     * instruction traps into the lazy coprocessor enable. */
    __asm__ volatile("esp.zero.q q0");

    for (int i = 0; i < pie_n_cases; i++) {
        pie_run_case(&st, &pie_cases[i], h);
        for (int k = 0; k < PIE_N_HASH; k++) {
            if (h[k] != pie_expect[i][k]) {
                if (bad < 10) {
                    FAIL_MSG("pie", "case %d %s: %s %08" PRIx32 ", silicon %08" PRIx32, i,
                             pie_cases[i].name, k_pie_part[k], h[k], pie_expect[i][k]);
                }
                bad++;
                break;
            }
        }
    }
    /* Leave CFG as IDF expects it; it is not part of the task context. PIE
     * register fields reach x8-x15 and x24-x31 only, hence a0. */
    register uint32_t cfg __asm__("a0") = 0;
    __asm__ volatile("esp.movx.w.cfg %0" :: "r"(cfg));
    ESP_LOGI(TAG, "  pie: %d cases, %d differ from silicon", pie_n_cases, bad);
    return bad == 0;
}
/* A hardware loop whose body ends on a compressed instruction, as esp-dsp's
 * dsps_dotprod_f32_arp4 builds it: the end distance (+14) is an odd number of
 * halfwords. The loop words are .word, as in pie/cases.S, so the app needs no
 * xesploop in -march. */
bool test_pie_hwloop(void)
{
    register uint32_t n __asm__("a5") = 4;
    uint32_t acc = 0, cnt = 0;

    __asm__ volatile(".option push\n"
                     ".option norvc\n"
                     ".word 0x0077c02b\n" /* esp.lp.setup 0, a5, +14 */
                     "addi %[acc], %[acc], 3\n"
                     "addi %[cnt], %[cnt], 1\n"
                     ".option rvc\n"
                     "c.nop\n"
                     "c.addi %[acc], 1\n" /* the loop end */
                     ".option pop\n"
                     : [acc] "+r"(acc), [cnt] "+r"(cnt)
                     : "r"(n));
    if (acc != 16 || cnt != 4) {
        FAIL_MSG("pie_hwloop", "acc %" PRIu32 " (want 16), cnt %" PRIu32 " (want 4)", acc, cnt);
        return false;
    }

    /* esp.lp.setupi: an immediate count and an odd halfword end (bit 15). */
    acc = 0;
    __asm__ volatile(".option push\n"
                     ".option norvc\n"
                     ".word 0x0051d02b\n" /* esp.lp.setupi 0, 5, +6 */
                     ".option rvc\n"
                     "c.nop\n"
                     "c.addi %[acc], 1\n" /* the loop end */
                     ".option pop\n"
                     : [acc] "+r"(acc));
    if (acc != 5) {
        FAIL_MSG("pie_hwloop", "setupi acc %" PRIu32 " (want 5)", acc);
        return false;
    }
    return true;
}

/* One tap of esp_h264's chroma interpolation: 64 * pixel + 32 in QACC, then
 * `esp.srcmb.u8.qacc ..., trunc`, the form with bit 29 clear. With CFG.vxrm
 * 0 the shift drops the half, so the pixels come back unchanged. The words
 * are .word, as in pie/cases.S. */
bool test_pie_trunc(void)
{
    static uint8_t in[16] __attribute__((aligned(16)));
    static uint8_t out[16] __attribute__((aligned(16)));
    static const uint8_t bias = 32, weight = 64;

    for (int i = 0; i < 16; i++) {
        in[i] = (uint8_t)(i * 17);
        out[i] = 0xA5;
    }
    {
        /* CFG is not part of the task context: do not inherit a vxrm. */
        register uint32_t cfg __asm__("a0") = 0;
        __asm__ volatile("esp.movx.w.cfg %0" :: "r"(cfg));
    }
    register uint8_t *src __asm__("a0") = in;
    register const uint8_t *b __asm__("a1") = &bias;
    register const uint8_t *w __asm__("a2") = &weight;
    register uint8_t *dst __asm__("a3") = out;
    register uint32_t sh __asm__("t3") = 6;

    __asm__ volatile(".word 0x0311001f\n" /* esp.vld.128.ip q0, a0, 0 */
                     ".word 0x0351989f\n" /* esp.vldbc.8.ip q6, a1, 0 */
                     ".word 0x03521c9f\n" /* esp.vldbc.8.ip q7, a2, 0 */
                     ".word 0x8000181b\n" /* esp.mov.u8.qacc q6 */
                     ".word 0x1e90241b\n" /* esp.vsmulas.u8.qacc q0, q7, 0 */
                     ".word 0x1fa60c9f\n" /* esp.srcmb.u8.qacc q3, t3, trunc */
                     ".word 0x83128c1f\n" /* esp.vst.128.ip q3, a3, 0 */
                     : "+r"(src), "+r"(b), "+r"(w), "+r"(dst)
                     : "r"(sh)
                     : "memory");
    for (int i = 0; i < 16; i++) {
        if (out[i] != in[i]) {
            FAIL_MSG("pie_trunc", "pixel %d: %u (want %u)", i, out[i], in[i]);
            return false;
        }
    }
    return true;
}
#endif /* CONFIG_EMU_TEST_PIE_FULL */
#endif /* EMU_TEST_PIE */

#if SOC_CPU_HAS_PIE
/* --------------- PIE, as the toolchain assembles it ---------------
 * The cases above are instruction words in the rev-3 encoding. These are
 * mnemonics, so they come out in the encoding the app is built for: xespv2p1
 * with CONFIG_ESP32P4_SELECTS_REV_LESS_V3, xespv2p2 otherwise. Each result is
 * checked against the same arithmetic in C. */
bool test_pie_asm(void)
{
    static int16_t a[8] __attribute__((aligned(16))) = {1, -2, 30000, -30000, 5, 6, 7, 8};
    static int16_t b[8] __attribute__((aligned(16))) = {10, -20, 30000, -30000, -5, 0, 100, -100};
    static int16_t sum[8] __attribute__((aligned(16)));
    static uint8_t lo[16] __attribute__((aligned(16)));

    /* The first PIE instruction of the task traps into the lazy enable. */
    __asm__ volatile("esp.zero.q q0");

    register int16_t *pa __asm__("a0") = a;
    register int16_t *pb __asm__("a1") = b;
    register int16_t *ps __asm__("a2") = sum;
    register uint8_t *pl __asm__("a3") = lo;
    __asm__ volatile("esp.vld.128.ip q0, a0, 0\n"
                     "esp.vld.128.ip q1, a1, 0\n"
                     "esp.vadd.s16 q2, q0, q1\n" /* saturates */
                     "esp.vmin.u8 q3, q0, q1\n"
                     "esp.vst.128.ip q2, a2, 0\n"
                     "esp.vst.128.ip q3, a3, 0\n"
                     : "+r"(pa), "+r"(pb), "+r"(ps), "+r"(pl)
                     :
                     : "memory");

    for (int i = 0; i < 8; i++) {
        int32_t want = (int32_t)a[i] + b[i];
        want = want > INT16_MAX ? INT16_MAX : want < INT16_MIN ? INT16_MIN : want;
        if (sum[i] != want) {
            FAIL_MSG("pie_asm", "vadd.s16 lane %d: %d (want %d)", i, sum[i], (int)want);
            return false;
        }
    }
    const uint8_t *ba = (const uint8_t *)a, *bb = (const uint8_t *)b;
    for (int i = 0; i < 16; i++) {
        uint8_t want = ba[i] < bb[i] ? ba[i] : bb[i];
        if (lo[i] != want) {
            FAIL_MSG("pie_asm", "vmin.u8 byte %d: %u (want %u)", i, lo[i], want);
            return false;
        }
    }

    /* CFG through a GPR and back: the two misaligned-access bits. */
    register uint32_t cfg __asm__("a0") = 3;
    register uint32_t got __asm__("a1") = 0;
    __asm__ volatile("esp.movx.w.cfg a0\n"
                     "esp.movx.r.cfg a1\n"
                     : "+r"(got)
                     : "r"(cfg));
    uint32_t read = got;
    cfg = 0; /* as IDF expects it: CFG is not part of the task context */
    __asm__ volatile("esp.movx.w.cfg a0" :: "r"(cfg));
    if ((read & 3) != 3) {
        FAIL_MSG("pie_asm", "CFG read back %08" PRIx32 " after writing 3", read);
        return false;
    }
    return true;
}
#endif /* SOC_CPU_HAS_PIE */
