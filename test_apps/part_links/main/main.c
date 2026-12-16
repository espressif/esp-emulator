/*
 * SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
 *
 * SPDX-License-Identifier: Apache-2.0
 */

/* The firmware of the part-links example board (examples/boards/part-links):
 * parts wired to one another as well as to the chip, read through the stock
 * drivers. Nothing here knows the parts are virtual, or that some of them
 * talk only to each other.
 *
 * ESP32-S3. What it reads, a line each:
 *
 * - KNOB: a potentiometer's wiper on GPIO 1, read by the chip's own ADC
 *   (ADC1 channel 0, 12 dB, curve-fitting calibration) and by an ADS1115 at
 *   0x48 on I2C GPIO 5 (SDA) and 6 (SCL), whose input A0 is wired to the
 *   same wiper. `KNOB: chip=<mV> ads=<mV>`: the two agree as the knob turns.
 * - BUTTONS: two push buttons between GPIO 4 and ground, read as one pin
 *   with its pull-up. `BUTTONS: pressed` while either is down, `BUTTONS:
 *   released` when both are up.
 * - SWITCH: two SHT31s, both at 0x44, behind a TCA9548A at 0x70 on the same
 *   bus, one behind channel 0 and one behind channel 1. The firmware opens
 *   each channel in turn and reads the sensor behind it. `SWITCH:
 *   ch0=<°C> ch1=<°C>`.
 * - CHAIN: two 74HC595 shift registers on one chip select, SPI2 with MOSI on
 *   GPIO 11, SCLK on 12 and CS on 10, the first one's serial out wired to
 *   the second one's data in. The firmware writes two bytes in one transfer:
 *   the second ends on the first register, and the first is pushed on into
 *   the second. `CHAIN: wrote A5 3C`.
 * - LOOP: the chip's UART1 transmitting on GPIO 17 and receiving on GPIO
 *   16, the two pads wired to each other on the board and no part on them.
 *   The firmware sends a line and reads it back. `LOOP: read back
 *   part-links`.
 *
 * It prints `PART_LINKS: ready` once everything is set up, then a line of
 * each every half second.
 */
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "driver/gpio.h"
#include "driver/i2c_master.h"
#include "driver/spi_master.h"
#include "driver/uart.h"
#include "esp_adc/adc_cali.h"
#include "esp_adc/adc_cali_scheme.h"
#include "esp_adc/adc_oneshot.h"
#include "esp_err.h"

#define I2C_SDA 5
#define I2C_SCL 6
#define KNOB_PAD 1
#define BUTTONS_PAD 4
#define CHAIN_CS 10
#define CHAIN_MOSI 11
#define CHAIN_CLK 12
#define LOOP_TX 17
#define LOOP_RX 16

#define ADS1115_ADDR 0x48
#define TCA9548A_ADDR 0x70
#define SHT31_ADDR 0x44
/* One-shot, AIN0 against ground, ±4.096 V, 128 samples a second, comparator
 * off: a code is 0.125 mV. */
#define ADS1115_START_A0 0xC383

static i2c_master_bus_handle_t s_bus;
static i2c_master_dev_handle_t s_ads;
static i2c_master_dev_handle_t s_mux;
static i2c_master_dev_handle_t s_sht;
static spi_device_handle_t s_chain;
static adc_oneshot_unit_handle_t s_adc;
static adc_cali_handle_t s_cali;
static adc_channel_t s_chan;

static void i2c_init(void)
{
    i2c_master_bus_config_t bus_cfg = {
        .i2c_port = 0,
        .scl_io_num = I2C_SCL,
        .sda_io_num = I2C_SDA,
        .clk_source = I2C_CLK_SRC_DEFAULT,
        .glitch_ignore_cnt = 7,
        .flags.enable_internal_pullup = true,
    };
    ESP_ERROR_CHECK(i2c_new_master_bus(&bus_cfg, &s_bus));
}

static i2c_master_dev_handle_t i2c_device(uint16_t addr)
{
    i2c_device_config_t cfg = {
        .dev_addr_length = I2C_ADDR_BIT_LEN_7,
        .device_address = addr,
        .scl_speed_hz = 100000,
    };
    i2c_master_dev_handle_t dev;
    ESP_ERROR_CHECK(i2c_master_bus_add_device(s_bus, &cfg, &dev));
    return dev;
}

static void knob_init(void)
{
    s_ads = i2c_device(ADS1115_ADDR);
    adc_unit_t unit;
    ESP_ERROR_CHECK(adc_oneshot_io_to_channel(KNOB_PAD, &unit, &s_chan));
    adc_oneshot_unit_init_cfg_t init = { .unit_id = unit };
    ESP_ERROR_CHECK(adc_oneshot_new_unit(&init, &s_adc));
    adc_oneshot_chan_cfg_t chan = { .atten = ADC_ATTEN_DB_12, .bitwidth = ADC_BITWIDTH_DEFAULT };
    ESP_ERROR_CHECK(adc_oneshot_config_channel(s_adc, s_chan, &chan));
    adc_cali_curve_fitting_config_t cali = {
        .unit_id = unit, .chan = s_chan, .atten = ADC_ATTEN_DB_12, .bitwidth = ADC_BITWIDTH_DEFAULT,
    };
    ESP_ERROR_CHECK(adc_cali_create_scheme_curve_fitting(&cali, &s_cali));
}

/* The ADS1115's reading of A0 in millivolts: start a one-shot conversion,
 * wait one conversion time (1/128 s), read the conversion register. */
static esp_err_t ads1115_read_mv(int *mv)
{
    const uint8_t start[] = { 0x01, ADS1115_START_A0 >> 8, ADS1115_START_A0 & 0xFF };
    esp_err_t err = i2c_master_transmit(s_ads, start, sizeof start, 100);
    if (err != ESP_OK) {
        return err;
    }
    vTaskDelay(pdMS_TO_TICKS(10));
    const uint8_t conversion = 0x00;
    uint8_t code[2];
    err = i2c_master_transmit_receive(s_ads, &conversion, 1, code, sizeof code, 100);
    if (err == ESP_OK) {
        *mv = (int16_t)((code[0] << 8) | code[1]) / 8;
    }
    return err;
}

static void knob_report(void)
{
    int raw = 0, chip = 0, ads = 0;
    ESP_ERROR_CHECK(adc_oneshot_read(s_adc, s_chan, &raw));
    ESP_ERROR_CHECK(adc_cali_raw_to_voltage(s_cali, raw, &chip));
    esp_err_t err = ads1115_read_mv(&ads);
    if (err != ESP_OK) {
        printf("KNOB: chip=%d ads=err %s\n", chip, esp_err_to_name(err));
    } else {
        printf("KNOB: chip=%d ads=%d\n", chip, ads);
    }
}

static void buttons_init(void)
{
    gpio_config_t io = {
        .pin_bit_mask = 1ULL << BUTTONS_PAD,
        .mode = GPIO_MODE_INPUT,
        .pull_up_en = GPIO_PULLUP_ENABLE,
    };
    ESP_ERROR_CHECK(gpio_config(&io));
}

/* Either button pulls GPIO 4 low; with both up, the pull-up holds it high. */
static void buttons_report(void)
{
    printf("BUTTONS: %s\n", gpio_get_level(BUTTONS_PAD) ? "released" : "pressed");
}

static void switch_init(void)
{
    s_mux = i2c_device(TCA9548A_ADDR);
    s_sht = i2c_device(SHT31_ADDR);
}

/* The SHT31 checksum: CRC-8, polynomial 0x31, initial 0xFF. */
static uint8_t crc8(const uint8_t *data, int len)
{
    uint8_t crc = 0xFF;
    for (int i = 0; i < len; i++) {
        crc ^= data[i];
        for (int b = 0; b < 8; b++) {
            crc = (crc & 0x80) ? (uint8_t)((crc << 1) ^ 0x31) : (uint8_t)(crc << 1);
        }
    }
    return crc;
}

/* The SHT31 behind the open channel: single shot, high repeatability, no
 * clock stretching, the 15 ms measurement, then the six-byte read. */
static esp_err_t sht31_read(float *t)
{
    const uint8_t cmd[] = { 0x24, 0x00 };
    esp_err_t err = i2c_master_transmit(s_sht, cmd, sizeof cmd, 100);
    if (err != ESP_OK) {
        return err;
    }
    vTaskDelay(pdMS_TO_TICKS(20));
    uint8_t b[6];
    err = i2c_master_receive(s_sht, b, sizeof b, 100);
    if (err != ESP_OK) {
        return err;
    }
    if (crc8(b, 2) != b[2]) {
        return ESP_ERR_INVALID_CRC;
    }
    *t = -45.0f + 175.0f * (float)((b[0] << 8) | b[1]) / 65535.0f;
    return ESP_OK;
}

/* Open one channel of the switch, closing the other, and read the sensor
 * behind it. */
static esp_err_t switch_read(int channel, float *t)
{
    const uint8_t control = 1 << channel;
    esp_err_t err = i2c_master_transmit(s_mux, &control, 1, 100);
    return err == ESP_OK ? sht31_read(t) : err;
}

static void switch_report(void)
{
    char ch[2][32];
    for (int i = 0; i < 2; i++) {
        float t = 0;
        esp_err_t err = switch_read(i, &t);
        if (err == ESP_OK) {
            snprintf(ch[i], sizeof ch[i], "%.1f", t);
        } else {
            snprintf(ch[i], sizeof ch[i], "err %s", esp_err_to_name(err));
        }
    }
    printf("SWITCH: ch0=%s ch1=%s\n", ch[0], ch[1]);
}

/* SPI2 on its own pads, only written: no MISO. */
static void chain_init(void)
{
    const spi_bus_config_t bus = {
        .mosi_io_num = CHAIN_MOSI,
        .miso_io_num = -1,
        .sclk_io_num = CHAIN_CLK,
        .quadwp_io_num = -1,
        .quadhd_io_num = -1,
    };
    ESP_ERROR_CHECK(spi_bus_initialize(SPI2_HOST, &bus, SPI_DMA_DISABLED));
    const spi_device_interface_config_t dev = {
        .clock_speed_hz = 1000000,
        .mode = 0,
        .spics_io_num = CHAIN_CS,
        .queue_size = 1,
    };
    ESP_ERROR_CHECK(spi_bus_add_device(SPI2_HOST, &dev, &s_chain));
}

/* Two bytes in one transfer. The chip select rising at its end latches both
 * registers. */
static void chain_report(void)
{
    static const uint8_t bytes[] = { 0xA5, 0x3C };
    spi_transaction_t t = { .length = 8 * sizeof bytes, .tx_buffer = bytes };
    esp_err_t err = spi_device_transmit(s_chain, &t);
    if (err == ESP_OK) {
        printf("CHAIN: wrote %02X %02X\n", bytes[0], bytes[1]);
    } else {
        printf("CHAIN: err %s\n", esp_err_to_name(err));
    }
}

static void loop_init(void)
{
    const uart_config_t cfg = {
        .baud_rate = 115200,
        .data_bits = UART_DATA_8_BITS,
        .parity = UART_PARITY_DISABLE,
        .stop_bits = UART_STOP_BITS_1,
        .flow_ctrl = UART_HW_FLOWCTRL_DISABLE,
        .source_clk = UART_SCLK_DEFAULT,
    };
    ESP_ERROR_CHECK(uart_driver_install(UART_NUM_1, 256, 0, 0, NULL, 0));
    ESP_ERROR_CHECK(uart_param_config(UART_NUM_1, &cfg));
    ESP_ERROR_CHECK(uart_set_pin(UART_NUM_1, LOOP_TX, LOOP_RX, UART_PIN_NO_CHANGE, UART_PIN_NO_CHANGE));
}

/* A line out on GPIO 17, and back in on GPIO 16 through the board's wire. */
static void loop_report(void)
{
    static const char sent[] = "part-links";
    char got[sizeof sent] = { 0 };
    uart_flush_input(UART_NUM_1);
    uart_write_bytes(UART_NUM_1, sent, sizeof sent - 1);
    int n = uart_read_bytes(UART_NUM_1, got, sizeof sent - 1, pdMS_TO_TICKS(100));
    if (n == (int)sizeof sent - 1 && memcmp(got, sent, n) == 0) {
        printf("LOOP: read back %s\n", got);
    } else {
        printf("LOOP: read %d of %d bytes\n", n < 0 ? 0 : n, (int)sizeof sent - 1);
    }
}

void app_main(void)
{
    i2c_init();
    knob_init();
    buttons_init();
    switch_init();
    chain_init();
    loop_init();
    printf("PART_LINKS: ready\n");
    for (;;) {
        knob_report();
        buttons_report();
        switch_report();
        chain_report();
        loop_report();
        vTaskDelay(pdMS_TO_TICKS(500));
    }
}
