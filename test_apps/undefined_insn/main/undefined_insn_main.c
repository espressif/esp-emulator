/*
 * An instruction word the emulator does not decode has to end in ESP-IDF's
 * panic handler, which restarts the chip.
 *
 * The word is in the hardware loop's opcode (0x2B) with funct3 6, which no
 * loop instruction uses. ESP-IDF's trap vector takes an illegal word in this
 * opcode for the loop unit used in an ISR and aborts ("Coprocessors must not
 * be used in ISRs!"), which is the panic expected here.
 *
 * Boot 1 runs the word on the main task, which starts on core 0. Boot 2 sees
 * the panic reset and prints the footer the suite waits for.
 *
 * Not run on a board: what the silicon does with this word is not known.
 */
#include <stdio.h>

#include "esp_cpu.h"
#include "esp_system.h"

#define UNDEFINED_WORD 0x0000602b

void app_main(void)
{
    if (esp_reset_reason() == ESP_RST_PANIC) {
        printf("UNDEFINED_INSN: done, restarted by the panic handler\n");
        return;
    }
    printf("UNDEFINED_INSN: core %d runs %08x\n", esp_cpu_get_core_id(), UNDEFINED_WORD);
    __asm__ volatile(".word 0x0000602b");
    printf("UNDEFINED_INSN: done, the word ran\n");
}
