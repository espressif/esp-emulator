/*
 * SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
 *
 * SPDX-License-Identifier: Apache-2.0
 */

/* An OBD-II scan tool: the engine speed read over CAN with the stock esp_twai
 * driver.
 *
 * The firmware side of the co-simulation TWAI channel: a part is the car's
 * engine controller, and nothing here knows it is virtual. The bus runs at
 * 500 kbit/s with 11-bit identifiers (ISO 15765-4). The request goes to the
 * functional identifier 7DF as `02 01 0C` (service 01, PID 0C); the answer
 * comes from 7E8 as `04 41 0C HH LL`, the engine speed (HH * 256 + LL) / 4
 * revolutions per minute.
 *
 * The transceiver is on TX 4 and RX 5. The node needs an acknowledge: with
 * nobody on the bus the request ends in an ACK error and the read times out.
 *
 * It reads the speed three times, then prints `TWAI_OBD2: done`, then reads
 * it once a second, so a change made to the part shows in the output.
 */
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include "freertos/FreeRTOS.h"
#include "freertos/semphr.h"
#include "freertos/task.h"
#include "esp_attr.h"
#include "esp_err.h"
#include "esp_twai.h"
#include "esp_twai_onchip.h"

#define TX_PIN 4
#define RX_PIN 5

#define OBD_REQUEST 0x7DF
#define OBD_RESPONSE 0x7E8
#define PID_ENGINE_RPM 0x0C

static SemaphoreHandle_t s_answered;
static uint8_t s_answer[TWAI_FRAME_MAX_LEN];
static volatile uint32_t s_answer_id;

static bool IRAM_ATTR on_rx(twai_node_handle_t node, const twai_rx_done_event_data_t *edata, void *user)
{
    uint8_t data[TWAI_FRAME_MAX_LEN] = { 0 };
    twai_frame_t frame = { .buffer = data, .buffer_len = sizeof data };
    BaseType_t woken = pdFALSE;
    if (twai_node_receive_from_isr(node, &frame) == ESP_OK && frame.header.id == OBD_RESPONSE) {
        memcpy(s_answer, data, sizeof s_answer);
        s_answer_id = frame.header.id;
        xSemaphoreGiveFromISR(s_answered, &woken);
    }
    return woken == pdTRUE;
}

/* Ask for the engine speed: revolutions per minute, or -1 with `why` saying
 * what went wrong. */
static int read_rpm(twai_node_handle_t node, const char **why)
{
    static const uint8_t request[8] = { 0x02, 0x01, PID_ENGINE_RPM };
    twai_frame_t tx = { .header = { .id = OBD_REQUEST }, .buffer = (uint8_t *)request, .buffer_len = sizeof request };
    xSemaphoreTake(s_answered, 0);
    if (twai_node_transmit(node, &tx, 100) != ESP_OK) {
        *why = "transmit";
        return -1;
    }
    if (xSemaphoreTake(s_answered, pdMS_TO_TICKS(200)) != pdTRUE) {
        *why = "timeout";
        return -1;
    }
    if (s_answer[0] != 4 || s_answer[1] != 0x41 || s_answer[2] != PID_ENGINE_RPM) {
        *why = "frame";
        return -1;
    }
    return (s_answer[3] << 8 | s_answer[4]) / 4;
}

void app_main(void)
{
    s_answered = xSemaphoreCreateBinary();
    twai_node_handle_t node = NULL;
    const twai_onchip_node_config_t cfg = {
        .io_cfg = { .tx = TX_PIN, .rx = RX_PIN, .quanta_clk_out = -1, .bus_off_indicator = -1 },
        .bit_timing = { .bitrate = 500000 },
        .tx_queue_depth = 4,
    };
    const twai_event_callbacks_t cbs = { .on_rx_done = on_rx };
    ESP_ERROR_CHECK(twai_new_node_onchip(&cfg, &node));
    ESP_ERROR_CHECK(twai_node_register_event_callbacks(node, &cbs, NULL));
    ESP_ERROR_CHECK(twai_node_enable(node));

    for (int i = 0; i < 3; i++) {
        const char *why = "";
        int rpm = read_rpm(node, &why);
        if (rpm < 0) {
            printf("OBD2: read=%d err=%s\n", i, why);
        } else {
            printf("OBD2: read=%d from=%03x rpm=%d\n", i, (unsigned)s_answer_id, rpm);
        }
    }
    twai_node_status_t status = { 0 };
    twai_node_get_info(node, &status, NULL);
    printf("OBD2: tec=%u rec=%u\n", status.tx_error_count, status.rx_error_count);
    printf("TWAI_OBD2: done\n");
    fflush(stdout);

    for (;;) {
        vTaskDelay(pdMS_TO_TICKS(1000));
        const char *why = "";
        int rpm = read_rpm(node, &why);
        if (rpm < 0) {
            printf("RPM: err=%s\n", why);
        } else {
            printf("RPM: %d\n", rpm);
        }
        fflush(stdout);
    }
}
