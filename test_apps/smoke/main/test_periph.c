/*
 * SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
 *
 * SPDX-License-Identifier: Apache-2.0
 */

/*
 * Console output, GPIO and RMT.
 */
#include "test_smoke.h"
#if SOC_PCNT_SUPPORTED
#include "driver/pulse_cnt.h"
#endif
#if EMU_TEST_TWAI
#include "esp_twai.h"
#include "esp_twai_onchip.h"
#endif
#if EMU_TEST_ETM
#include "driver/gptimer.h"
#include "driver/gptimer_etm.h"
#include "driver/gpio_etm.h"
#include "esp_etm.h"
#endif

/* --------------- 5. UART / printf --------------- */

bool test_printf(void)
{
    printf("  printf test: int=%d str=%s hex=0x%x unsigned=%u ptr=%p\n",
           -123, "test_string", 0xCAFE, 99u, (void *)0x12345678);

    /* Long string - verify no crash */
    char long_str[256];
    memset(long_str, 'A', sizeof(long_str) - 1);
    long_str[sizeof(long_str) - 1] = '\0';
    printf("  long string (255 chars): %.20s...\n", long_str);

    return true;
}

/* --------------- 6. GPIO --------------- */

bool test_gpio(void)
{
    const char *TN = "gpio";
    esp_err_t err;

    gpio_config_t io_conf = {
        .pin_bit_mask = (1ULL << 2),
        .mode = GPIO_MODE_OUTPUT,
        .pull_up_en = GPIO_PULLUP_DISABLE,
        .pull_down_en = GPIO_PULLDOWN_DISABLE,
        .intr_type = GPIO_INTR_DISABLE,
    };
    err = gpio_config(&io_conf);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "gpio_config: %s", esp_err_to_name(err));
        return false;
    }

    err = gpio_set_level(2, 1);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "set_level high: %s", esp_err_to_name(err));
        return false;
    }

    /* Read back - may return 0 in emulator (no loopback), just check no crash */
    int level = gpio_get_level(2);
    ESP_LOGI(TAG, "  GPIO2 read back: %d", level);

    err = gpio_set_level(2, 0);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "set_level low: %s", esp_err_to_name(err));
        return false;
    }

    return true;
}

/* --------------- 6b. RMT TX --------------- */

#if SOC_RMT_SUPPORTED
/* Transmit 128 symbols through a 48-word channel — more than 2.5 memory
 * blocks, so the driver's ping-pong path (TX_THR_EVENT refills + wrap mode)
 * must work, not just TX_END. A second short transmit checks the channel
 * survives reuse. */
bool test_rmt_tx(void)
{
    const char *TN = "rmt_tx";
    esp_err_t err;

    rmt_channel_handle_t chan = NULL;
    rmt_tx_channel_config_t cfg = {
        .clk_src = RMT_CLK_SRC_DEFAULT,
        .gpio_num = 8,
        .mem_block_symbols = SOC_RMT_MEM_WORDS_PER_CHANNEL,
        .resolution_hz = 10 * 1000 * 1000, /* 10 MHz, 0.1 us per tick */
        .trans_queue_depth = 4,
    };
    err = rmt_new_tx_channel(&cfg, &chan);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "rmt_new_tx_channel: %s", esp_err_to_name(err));
        return false;
    }

    rmt_encoder_handle_t copy_enc = NULL;
    rmt_copy_encoder_config_t enc_cfg = {};
    err = rmt_new_copy_encoder(&enc_cfg, &copy_enc);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "rmt_new_copy_encoder: %s", esp_err_to_name(err));
        rmt_del_channel(chan);
        return false;
    }

    err = rmt_enable(chan);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "rmt_enable: %s", esp_err_to_name(err));
        goto fail;
    }

    static rmt_symbol_word_t syms[128];
    for (size_t i = 0; i < sizeof(syms) / sizeof(syms[0]); i++) {
        /* WS2812-ish 1.0 us bit: 0.4 us high, 0.6 us low. */
        syms[i] = (rmt_symbol_word_t) {
            .level0 = 1, .duration0 = 4,
            .level1 = 0, .duration1 = 6,
        };
    }

    rmt_transmit_config_t tx_cfg = { .loop_count = 0 };
    err = rmt_transmit(chan, copy_enc, syms, sizeof(syms), &tx_cfg);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "rmt_transmit: %s", esp_err_to_name(err));
        goto fail;
    }
    err = rmt_tx_wait_all_done(chan, 1000);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "rmt_tx_wait_all_done (ping-pong): %s", esp_err_to_name(err));
        goto fail;
    }

    /* Channel reuse: a short second frame must also complete. */
    err = rmt_transmit(chan, copy_enc, syms, 8 * sizeof(syms[0]), &tx_cfg);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "rmt_transmit #2: %s", esp_err_to_name(err));
        goto fail;
    }
    err = rmt_tx_wait_all_done(chan, 1000);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "rmt_tx_wait_all_done #2: %s", esp_err_to_name(err));
        goto fail;
    }

    rmt_disable(chan);
    rmt_del_encoder(copy_enc);
    rmt_del_channel(chan);
    return true;

fail:
    rmt_disable(chan);
    rmt_del_encoder(copy_enc);
    rmt_del_channel(chan);
    return false;
}
#endif /* SOC_RMT_SUPPORTED */

/* --------------- 7. LEDC --------------- */

#if SOC_LEDC_SUPPORTED
/* ledc_channel_config() reserves this pin for the lifetime of the process, so
 * it must not overlap a pin a later test claims: S31's EMAC defaults take
 * GPIO 5-6 and 8-19 (MDC is 5), and the RMT test uses GPIO 8. */
#define LEDC_TEST_GPIO 4

static volatile int s_ledc_fade_cbs;

static bool ledc_on_fade_end(const ledc_cb_param_t *param, void *user_arg)
{
    if (param->event == LEDC_FADE_END_EVT) {
        s_ledc_fade_cbs++;
    }
    return false;
}

/* 5 kHz / 13-bit PWM: set a duty and read it back, then run a 200 ms
 * hardware fade with LEDC_FADE_WAIT_DONE — completion travels through the
 * LEDC fade-end interrupt, and the blocking time must track the request. */
bool test_ledc(void)
{
    const char *TN = "ledc";
    esp_err_t err;

    ledc_timer_config_t tcfg = {
        .speed_mode = LEDC_LOW_SPEED_MODE,
        .duty_resolution = LEDC_TIMER_13_BIT,
        .timer_num = LEDC_TIMER_0,
        .freq_hz = 5000,
        .clk_cfg = LEDC_AUTO_CLK,
    };
    err = ledc_timer_config(&tcfg);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "ledc_timer_config: %s", esp_err_to_name(err));
        return false;
    }
    ledc_channel_config_t ccfg = {
        .speed_mode = LEDC_LOW_SPEED_MODE,
        .channel = LEDC_CHANNEL_0,
        .timer_sel = LEDC_TIMER_0,
        .intr_type = LEDC_INTR_DISABLE,
        .gpio_num = LEDC_TEST_GPIO,
        .duty = 0,
        .hpoint = 0,
    };
    err = ledc_channel_config(&ccfg);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "ledc_channel_config: %s", esp_err_to_name(err));
        return false;
    }

    uint32_t freq = ledc_get_freq(LEDC_LOW_SPEED_MODE, LEDC_TIMER_0);
    if (freq < 4900 || freq > 5100) {
        FAIL_MSG(TN, "freq readback: %u (want ~5000)", (unsigned)freq);
        return false;
    }

    err = ledc_set_duty(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0, 4096);
    if (err != ESP_OK) { FAIL_MSG(TN, "ledc_set_duty: %s", esp_err_to_name(err)); return false; }
    err = ledc_update_duty(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0);
    if (err != ESP_OK) { FAIL_MSG(TN, "ledc_update_duty: %s", esp_err_to_name(err)); return false; }
    vTaskDelay(pdMS_TO_TICKS(5)); /* > one 200 us PWM period for the latch */
    uint32_t duty = ledc_get_duty(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0);
    if (duty != 4096) {
        FAIL_MSG(TN, "duty readback after update: %u (want 4096)", (unsigned)duty);
        return false;
    }

    err = ledc_fade_func_install(0);
    if (err != ESP_OK) { FAIL_MSG(TN, "fade_func_install: %s", esp_err_to_name(err)); return false; }
    ledc_cbs_t cbs = { .fade_cb = ledc_on_fade_end };
    err = ledc_cb_register(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0, &cbs, NULL);
    if (err != ESP_OK) { FAIL_MSG(TN, "ledc_cb_register: %s", esp_err_to_name(err)); goto fail; }

    int64_t t0 = esp_timer_get_time();
    err = ledc_set_fade_with_time(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0, 8191, 200);
    if (err != ESP_OK) { FAIL_MSG(TN, "set_fade_with_time: %s", esp_err_to_name(err)); goto fail; }
    err = ledc_fade_start(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0, LEDC_FADE_WAIT_DONE);
    if (err != ESP_OK) { FAIL_MSG(TN, "ledc_fade_start: %s", esp_err_to_name(err)); goto fail; }
    int64_t dt_us = esp_timer_get_time() - t0;

    duty = ledc_get_duty(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0);
    if (duty != 8191) {
        FAIL_MSG(TN, "duty after fade: %u (want 8191)", (unsigned)duty);
        goto fail;
    }
    /* The hardware fade must take real emulated time in the right ballpark
     * (the driver quantizes scale/cycle, so allow a generous window). */
    if (dt_us < 100000 || dt_us > 450000) {
        FAIL_MSG(TN, "200 ms fade took %lld us", (long long)dt_us);
        goto fail;
    }
    if (s_ledc_fade_cbs != 1) {
        FAIL_MSG(TN, "fade-end callbacks: %d (want 1)", s_ledc_fade_cbs);
        goto fail;
    }

    ledc_fade_func_uninstall();
    ledc_stop(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0, 0);
    return true;

fail:
    ledc_fade_func_uninstall();
    ledc_stop(LEDC_LOW_SPEED_MODE, LEDC_CHANNEL_0, 0);
    return false;
}
#endif /* SOC_LEDC_SUPPORTED */
#if SOC_PCNT_SUPPORTED
#define PCNT_TEST_GPIO 4

static volatile int s_pcnt_watch_hits;
static volatile int s_pcnt_last_watch;

static bool pcnt_on_reach(pcnt_unit_handle_t unit,
                          const pcnt_watch_event_data_t *edata, void *user_ctx)
{
    s_pcnt_watch_hits++;
    s_pcnt_last_watch = edata->watch_point_value;
    return false;
}

/* Count software-driven edges on a pin routed into PCNT through the GPIO
 * matrix (the pin runs INPUT_OUTPUT so gpio_set_level feeds the counter),
 * with a watch point delivering its event through the PCNT interrupt. */
bool test_pcnt(void)
{
    const char *TN = "pcnt";
    esp_err_t err;
    pcnt_unit_handle_t unit = NULL;
    pcnt_channel_handle_t chan = NULL;

    pcnt_unit_config_t ucfg = {
        .high_limit = 100,
        .low_limit = -100,
    };
    err = pcnt_new_unit(&ucfg, &unit);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "pcnt_new_unit: %s", esp_err_to_name(err));
        return false;
    }
    pcnt_chan_config_t ccfg = {
        .edge_gpio_num = PCNT_TEST_GPIO,
        .level_gpio_num = -1,
    };
    err = pcnt_new_channel(unit, &ccfg, &chan);
    if (err != ESP_OK) { FAIL_MSG(TN, "pcnt_new_channel: %s", esp_err_to_name(err)); goto fail; }
    err = pcnt_channel_set_edge_action(chan, PCNT_CHANNEL_EDGE_ACTION_INCREASE,
                                       PCNT_CHANNEL_EDGE_ACTION_HOLD);
    if (err != ESP_OK) { FAIL_MSG(TN, "set_edge_action: %s", esp_err_to_name(err)); goto fail; }
    err = pcnt_unit_add_watch_point(unit, 5);
    if (err != ESP_OK) { FAIL_MSG(TN, "add_watch_point: %s", esp_err_to_name(err)); goto fail; }
    pcnt_event_callbacks_t cbs = { .on_reach = pcnt_on_reach };
    err = pcnt_unit_register_event_callbacks(unit, &cbs, NULL);
    if (err != ESP_OK) { FAIL_MSG(TN, "register_event_callbacks: %s", esp_err_to_name(err)); goto fail; }
    err = pcnt_unit_enable(unit);
    if (err != ESP_OK) { FAIL_MSG(TN, "pcnt_unit_enable: %s", esp_err_to_name(err)); goto fail; }
    err = pcnt_unit_clear_count(unit);
    if (err != ESP_OK) { FAIL_MSG(TN, "pcnt_unit_clear_count: %s", esp_err_to_name(err)); goto fail; }
    err = pcnt_unit_start(unit);
    if (err != ESP_OK) { FAIL_MSG(TN, "pcnt_unit_start: %s", esp_err_to_name(err)); goto fail; }

    /* Drive the routed pad from software: 8 rising edges. */
    gpio_set_direction(PCNT_TEST_GPIO, GPIO_MODE_INPUT_OUTPUT);
    gpio_set_level(PCNT_TEST_GPIO, 0);
    for (int i = 0; i < 8; i++) {
        gpio_set_level(PCNT_TEST_GPIO, 1);
        gpio_set_level(PCNT_TEST_GPIO, 0);
    }
    int count = 0;
    err = pcnt_unit_get_count(unit, &count);
    if (err != ESP_OK) { FAIL_MSG(TN, "pcnt_unit_get_count: %s", esp_err_to_name(err)); goto fail; }
    if (count != 8) { FAIL_MSG(TN, "count after 8 rising edges: %d", count); goto fail; }

    /* The watch point at 5 must have fired exactly once, via the ISR. */
    vTaskDelay(pdMS_TO_TICKS(10));
    if (s_pcnt_watch_hits != 1 || s_pcnt_last_watch != 5) {
        FAIL_MSG(TN, "watch point: hits=%d last=%d (want 1 hit at 5)",
                 s_pcnt_watch_hits, s_pcnt_last_watch);
        goto fail;
    }

    /* Stopped unit must hold its count. */
    err = pcnt_unit_stop(unit);
    if (err != ESP_OK) { FAIL_MSG(TN, "pcnt_unit_stop: %s", esp_err_to_name(err)); goto fail; }
    gpio_set_level(PCNT_TEST_GPIO, 1);
    gpio_set_level(PCNT_TEST_GPIO, 0);
    pcnt_unit_get_count(unit, &count);
    if (count != 8) { FAIL_MSG(TN, "count moved while stopped: %d", count); goto fail; }

    pcnt_unit_disable(unit);
    pcnt_del_channel(chan);
    pcnt_del_unit(unit);
    return true;

fail:
    if (chan) pcnt_del_channel(chan);
    if (unit) { pcnt_unit_disable(unit); pcnt_del_unit(unit); }
    return false;
}
#endif /* SOC_PCNT_SUPPORTED */

#if EMU_TEST_ETM
/* A GPTimer alarm every 100 us through an ETM channel to a GPIO toggle task,
 * with PCNT counting the rising edges on the same pad (GitHub issue 58). The
 * alarm callback counts the alarms, and its ISR is what re-arms an
 * auto-reload alarm. The pad starts low and every alarm toggles it, so the
 * rising edges are half the alarms, rounded up. The pad is one no other case
 * uses and none of SPI2's IO_MUX pads (`soc/spi_pins.h`), which spi_iomux
 * keeps for the run: those are GPIO 0-5 on H2. */
#if CONFIG_IDF_TARGET_ESP32H2
#define ETM_TEST_GPIO 10
#else
#define ETM_TEST_GPIO 1
#endif

static volatile uint32_t s_etm_alarms;

static bool IRAM_ATTR etm_on_alarm(gptimer_handle_t timer,
                                   const gptimer_alarm_event_data_t *edata, void *user_ctx)
{
    s_etm_alarms++;
    return false;
}

bool test_etm(void)
{
    const char *TN = "etm";
    esp_err_t err;
    bool ok = false;
    gptimer_handle_t timer = NULL;
    esp_etm_event_handle_t event = NULL;
    esp_etm_task_handle_t task = NULL;
    esp_etm_channel_handle_t chan = NULL;
    pcnt_unit_handle_t unit = NULL;
    pcnt_channel_handle_t pchan = NULL;
    bool task_has_gpio = false, chan_enabled = false, unit_enabled = false;
    bool timer_enabled = false, timer_started = false;

    gptimer_config_t tcfg = {
        .clk_src = GPTIMER_CLK_SRC_DEFAULT,
        .direction = GPTIMER_COUNT_UP,
        .resolution_hz = 1000000,
    };
    err = gptimer_new_timer(&tcfg, &timer);
    if (err != ESP_OK) { FAIL_MSG(TN, "gptimer_new_timer: %s", esp_err_to_name(err)); goto out; }
    gptimer_alarm_config_t acfg = {
        .alarm_count = 100,
        .reload_count = 0,
        .flags.auto_reload_on_alarm = true,
    };
    err = gptimer_set_alarm_action(timer, &acfg);
    if (err != ESP_OK) { FAIL_MSG(TN, "gptimer_set_alarm_action: %s", esp_err_to_name(err)); goto out; }
    gptimer_event_callbacks_t cbs = { .on_alarm = etm_on_alarm };
    err = gptimer_register_event_callbacks(timer, &cbs, NULL);
    if (err != ESP_OK) { FAIL_MSG(TN, "register_event_callbacks: %s", esp_err_to_name(err)); goto out; }
    gptimer_etm_event_config_t ecfg = { .event_type = GPTIMER_ETM_EVENT_ALARM_MATCH };
    err = gptimer_new_etm_event(timer, &ecfg, &event);
    if (err != ESP_OK) { FAIL_MSG(TN, "gptimer_new_etm_event: %s", esp_err_to_name(err)); goto out; }

    gpio_config_t io = {
        .pin_bit_mask = 1ULL << ETM_TEST_GPIO,
        .mode = GPIO_MODE_INPUT_OUTPUT,
    };
    err = gpio_config(&io);
    if (err != ESP_OK) { FAIL_MSG(TN, "gpio_config: %s", esp_err_to_name(err)); goto out; }
    gpio_set_level(ETM_TEST_GPIO, 0);
    gpio_etm_task_config_t gcfg = { .action = GPIO_ETM_TASK_ACTION_TOG };
    err = gpio_new_etm_task(&gcfg, &task);
    if (err != ESP_OK) { FAIL_MSG(TN, "gpio_new_etm_task: %s", esp_err_to_name(err)); goto out; }
    err = gpio_etm_task_add_gpio(task, ETM_TEST_GPIO);
    if (err != ESP_OK) { FAIL_MSG(TN, "gpio_etm_task_add_gpio: %s", esp_err_to_name(err)); goto out; }
    task_has_gpio = true;
    esp_etm_channel_config_t chcfg = {};
    err = esp_etm_new_channel(&chcfg, &chan);
    if (err != ESP_OK) { FAIL_MSG(TN, "esp_etm_new_channel: %s", esp_err_to_name(err)); goto out; }
    err = esp_etm_channel_connect(chan, event, task);
    if (err != ESP_OK) { FAIL_MSG(TN, "esp_etm_channel_connect: %s", esp_err_to_name(err)); goto out; }

    pcnt_unit_config_t ucfg = {
        .high_limit = 32767,
        .low_limit = -1,
    };
    err = pcnt_new_unit(&ucfg, &unit);
    if (err != ESP_OK) { FAIL_MSG(TN, "pcnt_new_unit: %s", esp_err_to_name(err)); goto out; }
    pcnt_chan_config_t pcfg = {
        .edge_gpio_num = ETM_TEST_GPIO,
        .level_gpio_num = -1,
    };
    err = pcnt_new_channel(unit, &pcfg, &pchan);
    if (err != ESP_OK) { FAIL_MSG(TN, "pcnt_new_channel: %s", esp_err_to_name(err)); goto out; }
    err = pcnt_channel_set_edge_action(pchan, PCNT_CHANNEL_EDGE_ACTION_INCREASE,
                                       PCNT_CHANNEL_EDGE_ACTION_HOLD);
    if (err != ESP_OK) { FAIL_MSG(TN, "set_edge_action: %s", esp_err_to_name(err)); goto out; }
    err = pcnt_unit_enable(unit);
    if (err != ESP_OK) { FAIL_MSG(TN, "pcnt_unit_enable: %s", esp_err_to_name(err)); goto out; }
    unit_enabled = true;
    pcnt_unit_clear_count(unit);
    err = pcnt_unit_start(unit);
    if (err != ESP_OK) { FAIL_MSG(TN, "pcnt_unit_start: %s", esp_err_to_name(err)); goto out; }

    err = esp_etm_channel_enable(chan);
    if (err != ESP_OK) { FAIL_MSG(TN, "esp_etm_channel_enable: %s", esp_err_to_name(err)); goto out; }
    chan_enabled = true;
    s_etm_alarms = 0;
    err = gptimer_enable(timer);
    if (err != ESP_OK) { FAIL_MSG(TN, "gptimer_enable: %s", esp_err_to_name(err)); goto out; }
    timer_enabled = true;
    err = gptimer_start(timer);
    if (err != ESP_OK) { FAIL_MSG(TN, "gptimer_start: %s", esp_err_to_name(err)); goto out; }
    timer_started = true;
    vTaskDelay(pdMS_TO_TICKS(30));
    gptimer_stop(timer);
    timer_started = false;
    /* The last alarm's ISR may still be pending: let it count. */
    vTaskDelay(1);

    uint32_t alarms = s_etm_alarms;
    int edges = 0;
    err = pcnt_unit_get_count(unit, &edges);
    if (err != ESP_OK) { FAIL_MSG(TN, "pcnt_unit_get_count: %s", esp_err_to_name(err)); goto out; }
    printf("  %" PRIu32 " alarms, %d rising edges\n", alarms, edges);
    if (alarms < 100) {
        FAIL_MSG(TN, "%" PRIu32 " alarms in 30 ms (want 100 or more)", alarms);
    } else if (edges != (int)((alarms + 1) / 2)) {
        FAIL_MSG(TN, "%d rising edges for %" PRIu32 " alarms (want %" PRIu32 ")",
                 edges, alarms, (alarms + 1) / 2);
    } else {
        ok = true;
    }

out:
    if (timer_started) gptimer_stop(timer);
    if (timer_enabled) gptimer_disable(timer);
    if (timer) gptimer_del_timer(timer);
    if (unit_enabled) { pcnt_unit_stop(unit); pcnt_unit_disable(unit); }
    if (pchan) pcnt_del_channel(pchan);
    if (unit) pcnt_del_unit(unit);
    if (task_has_gpio) gpio_etm_task_rm_gpio(task, ETM_TEST_GPIO);
    if (task) esp_etm_del_task(task);
    if (event) esp_etm_del_event(event);
    if (chan_enabled) esp_etm_channel_disable(chan);
    if (chan) esp_etm_del_channel(chan);
    gpio_reset_pin(ETM_TEST_GPIO);
    return ok;
}
#endif /* EMU_TEST_ETM */

#if SOC_I2C_SUPPORTED
/* Nothing is wired to these pins — the emulator's I2C model ignores the GPIO
 * matrix — but the driver validates them, so they must be real on every chip:
 * GPIO 4 is taken by LEDC/PCNT above and 8-19 collides with S31's EMAC. */
#define I2C_TEST_SDA 3
#define I2C_TEST_SCL 7
/* The emulator's built-in 24Cxx-style test slave (periph/serial/i2c.rs). */
#define I2C_TEST_ADDR 0x50

/* Drive the real `i2c_master` driver against the built-in slave: probe finds
 * it and misses an empty address, then a register write and a
 * write-then-read (RSTART) round trip return what was stored. Everything
 * travels through the COMD/FIFO command sequence and the TRANS_COMPLETE
 * interrupt the driver waits on. */
bool test_i2c(void)
{
    const char *TN = "i2c";
    esp_err_t err;
    i2c_master_bus_handle_t bus = NULL;
    i2c_master_dev_handle_t dev = NULL;

    i2c_master_bus_config_t bus_cfg = {
        .clk_source = I2C_CLK_SRC_DEFAULT,
        .i2c_port = I2C_NUM_0,
        .scl_io_num = I2C_TEST_SCL,
        .sda_io_num = I2C_TEST_SDA,
        .glitch_ignore_cnt = 7,
        .flags.enable_internal_pullup = true,
    };
    err = i2c_new_master_bus(&bus_cfg, &bus);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "i2c_new_master_bus: %s", esp_err_to_name(err));
        return false;
    }

    err = i2c_master_probe(bus, I2C_TEST_ADDR, 500);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "probe 0x%02x: %s", I2C_TEST_ADDR, esp_err_to_name(err));
        goto fail;
    }
    /* An address with no device must NACK, not time out. */
    err = i2c_master_probe(bus, 0x55, 500);
    if (err != ESP_ERR_NOT_FOUND) {
        FAIL_MSG(TN, "probe of empty 0x55: %s (want NOT_FOUND)", esp_err_to_name(err));
        goto fail;
    }

    i2c_device_config_t dev_cfg = {
        .dev_addr_length = I2C_ADDR_BIT_LEN_7,
        .device_address = I2C_TEST_ADDR,
        .scl_speed_hz = 100000,
    };
    err = i2c_master_bus_add_device(bus, &dev_cfg, &dev);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "bus_add_device: %s", esp_err_to_name(err));
        goto fail;
    }

    /* Write [reg=0x20, 0xA5, 0x5A], then read those two bytes back. */
    const uint8_t wr[] = { 0x20, 0xA5, 0x5A };
    err = i2c_master_transmit(dev, wr, sizeof(wr), 1000);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "i2c_master_transmit: %s", esp_err_to_name(err));
        goto fail;
    }

    const uint8_t reg = 0x20;
    uint8_t rd[2] = { 0, 0 };
    err = i2c_master_transmit_receive(dev, &reg, 1, rd, sizeof(rd), 1000);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "i2c_master_transmit_receive: %s", esp_err_to_name(err));
        goto fail;
    }
    if (rd[0] != 0xA5 || rd[1] != 0x5A) {
        FAIL_MSG(TN, "read back 0x%02x 0x%02x (want 0xA5 0x5A)", rd[0], rd[1]);
        goto fail;
    }

    i2c_master_bus_rm_device(dev);
    i2c_del_master_bus(bus);
    return true;

fail:
    if (dev) i2c_master_bus_rm_device(dev);
    i2c_del_master_bus(bus);
    return false;
}
#endif /* SOC_I2C_SUPPORTED */

/* --------------- I2S standard mode, duplex --------------- */

#if SOC_I2S_SUPPORTED
/* I2S0 in standard mode, 16 kHz stereo 16-bit, the data output and input on
 * one pad so the receiver hears the transmitter. Moves half a second of a
 * ramp through the stock driver and checks three things: every write and
 * read completes (the DMA rings move), the ramp comes back unbroken, and
 * the half second took about half a second (the clock the driver programmed
 * paces the stream). */
#if CONFIG_IDF_TARGET_ESP32
#define I2S_DATA_PAD 18 /* GPIO 6 is the flash clock on this chip. */
#else
#define I2S_DATA_PAD 6
#endif
bool test_i2s(void)
{
    const char *TN = "i2s";
    enum { CHUNK = 2000, CHUNKS = 16, STEP = 137, BYTE_RATE = 16000 * 4 };
    static int16_t tx_buf[CHUNK / 2], rx_buf[CHUNK / 2];
    i2s_chan_handle_t tx = NULL, rx = NULL;
    esp_err_t err;

    i2s_chan_config_t chan_cfg = I2S_CHANNEL_DEFAULT_CONFIG(I2S_NUM_0, I2S_ROLE_MASTER);
    chan_cfg.auto_clear = true;
    err = i2s_new_channel(&chan_cfg, &tx, &rx);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "i2s_new_channel: %s", esp_err_to_name(err));
        return false;
    }
    i2s_std_config_t std_cfg = {
        .clk_cfg = I2S_STD_CLK_DEFAULT_CONFIG(16000),
        .slot_cfg = I2S_STD_PHILIPS_SLOT_DEFAULT_CONFIG(I2S_DATA_BIT_WIDTH_16BIT, I2S_SLOT_MODE_STEREO),
        .gpio_cfg = { .mclk = I2S_GPIO_UNUSED, .bclk = 4, .ws = 5, .dout = I2S_DATA_PAD, .din = I2S_DATA_PAD },
    };
    if ((err = i2s_channel_init_std_mode(tx, &std_cfg)) != ESP_OK ||
        (err = i2s_channel_init_std_mode(rx, &std_cfg)) != ESP_OK ||
        (err = i2s_channel_enable(tx)) != ESP_OK ||
        (err = i2s_channel_enable(rx)) != ESP_OK) {
        FAIL_MSG(TN, "bring-up: %s", esp_err_to_name(err));
        goto fail;
    }

    int16_t next = 0, last = 0;
    int run = 0, best = 0;
    int64_t t0 = esp_timer_get_time();
    for (int c = 0; c < CHUNKS; c++) {
        size_t n = 0;
        for (int i = 0; i < CHUNK / 2; i++) {
            tx_buf[i] = next;
            next += STEP;
        }
        err = i2s_channel_write(tx, tx_buf, CHUNK, &n, pdMS_TO_TICKS(1000));
        if (err != ESP_OK || n != CHUNK) {
            FAIL_MSG(TN, "write %d: %s, %u bytes", c, esp_err_to_name(err), (unsigned)n);
            goto fail;
        }
        err = i2s_channel_read(rx, rx_buf, CHUNK, &n, pdMS_TO_TICKS(1000));
        if (err != ESP_OK || n != CHUNK) {
            FAIL_MSG(TN, "read %d: %s, %u bytes", c, esp_err_to_name(err), (unsigned)n);
            goto fail;
        }
        /* The longest stretch of the ramp, across chunk boundaries. */
        for (int i = 0; i < CHUNK / 2; i++) {
            run = ((int16_t)(rx_buf[i] - last) == STEP) ? run + 1 : 0;
            best = run > best ? run : best;
            last = rx_buf[i];
        }
    }
    int ms = (int)((esp_timer_get_time() - t0) / 1000);
    int want_ms = CHUNK * CHUNKS * 1000 / BYTE_RATE;
    if (best < CHUNK) {
        FAIL_MSG(TN, "longest unbroken ramp read back is %d samples", best);
        goto fail;
    }
    if (ms < want_ms * 7 / 10 || ms > want_ms * 15 / 10) {
        FAIL_MSG(TN, "%d bytes at 16 kHz took %d ms, want about %d", CHUNK * CHUNKS, ms, want_ms);
        goto fail;
    }

    i2s_channel_disable(tx);
    i2s_channel_disable(rx);
    i2s_del_channel(tx);
    i2s_del_channel(rx);
    return true;

fail:
    i2s_channel_disable(tx);
    i2s_channel_disable(rx);
    i2s_del_channel(tx);
    i2s_del_channel(rx);
    return false;
}
#endif /* SOC_I2S_SUPPORTED */

/* --------------- SPI master on the IO MUX fast path --------------- */

#if SOC_GPSPI_SUPPORTED
/* Initialise SPI2 on the chip's default SPI pinout. Those pins are the ones
 * spi_periph_signal[].*_iomux_pin names, so the driver skips the GPIO matrix
 * and programs the pads' MCU_SEL instead. The emulator has to resolve a pad
 * through the IO MUX to see this bus at all -- the emulator's io_mux_firmware test reads
 * the pads back after this case runs, which is why the bus is left up. */
bool test_spi_iomux(void)
{
    const char *TN = "spi_iomux";

    spi_bus_config_t cfg = {
        .sclk_io_num = SPI2_IOMUX_PIN_NUM_CLK,
        .mosi_io_num = SPI2_IOMUX_PIN_NUM_MOSI,
        .miso_io_num = SPI2_IOMUX_PIN_NUM_MISO,
        .quadwp_io_num = -1,
        .quadhd_io_num = -1,
        .max_transfer_sz = 32,
    };
    esp_err_t err = spi_bus_initialize(SPI2_HOST, &cfg, SPI_DMA_DISABLED);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "spi_bus_initialize: %s", esp_err_to_name(err));
        return false;
    }

    spi_device_interface_config_t dev_cfg = {
        .clock_speed_hz = 1000000,
        .mode = 0,
        .spics_io_num = SPI2_IOMUX_PIN_NUM_CS,
        .queue_size = 1,
    };
    spi_device_handle_t dev = NULL;
    err = spi_bus_add_device(SPI2_HOST, &dev_cfg, &dev);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "spi_bus_add_device: %s", esp_err_to_name(err));
        spi_bus_free(SPI2_HOST);
        return false;
    }

    uint8_t tx[2] = { 0xA5, 0x5A };
    spi_transaction_t t = { .length = 8 * sizeof(tx), .tx_buffer = tx };
    err = spi_device_polling_transmit(dev, &t);
    if (err != ESP_OK) {
        FAIL_MSG(TN, "spi_device_polling_transmit: %s", esp_err_to_name(err));
        return false;
    }

    /* Deliberately not freed: the pad configuration is the artefact under
     * test. Report the pinout so a failure is readable without the emulator. */
    ESP_LOGI(TAG, "  SPI2 IO MUX pinout: clk=%d mosi=%d miso=%d cs=%d",
             SPI2_IOMUX_PIN_NUM_CLK, SPI2_IOMUX_PIN_NUM_MOSI,
             SPI2_IOMUX_PIN_NUM_MISO, SPI2_IOMUX_PIN_NUM_CS);
    return true;
}
#endif /* SOC_GPSPI_SUPPORTED */

/* --------------- TWAI, one node looped back on a pad --------------- */

#if EMU_TEST_TWAI
/* The transmit output and the receive input on one pad, as IDF's own tests
 * wire a node with no transceiver. In self-test mode with loopback the node
 * receives each frame it sends: a base, an extended and a remote frame come
 * back as sent. Without self-test nobody acknowledges, so one more frame
 * ends in an ACK error and a transmit error count of 8. */
#define TWAI_TEST_GPIO 4

typedef struct {
    twai_frame_t frame;
    uint8_t data[TWAI_FRAME_MAX_LEN];
    volatile int received;
    volatile int errors;
    volatile uint32_t error_flags;
} twai_test_ctx_t;

static bool IRAM_ATTR twai_test_on_rx(twai_node_handle_t node, const twai_rx_done_event_data_t *edata, void *user)
{
    twai_test_ctx_t *ctx = user;
    ctx->frame.buffer = ctx->data;
    ctx->frame.buffer_len = sizeof(ctx->data);
    if (twai_node_receive_from_isr(node, &ctx->frame) == ESP_OK) {
        ctx->received++;
    }
    return false;
}

static bool IRAM_ATTR twai_test_on_error(twai_node_handle_t node, const twai_error_event_data_t *edata, void *user)
{
    twai_test_ctx_t *ctx = user;
    ctx->errors++;
    ctx->error_flags |= edata->err_flags.val;
    return false;
}

static twai_node_handle_t twai_test_node(bool self_test, twai_test_ctx_t *ctx)
{
    twai_node_handle_t node = NULL;
    twai_onchip_node_config_t cfg = {
        .io_cfg = { .tx = TWAI_TEST_GPIO, .rx = TWAI_TEST_GPIO, .quanta_clk_out = -1, .bus_off_indicator = -1 },
        .bit_timing = { .bitrate = 500000 },
        .tx_queue_depth = 4,
        .flags = { .enable_self_test = self_test, .enable_loopback = true },
    };
    twai_event_callbacks_t cbs = { .on_rx_done = twai_test_on_rx, .on_error = twai_test_on_error };
    if (twai_new_node_onchip(&cfg, &node) != ESP_OK) {
        return NULL;
    }
    if (twai_node_register_event_callbacks(node, &cbs, ctx) != ESP_OK || twai_node_enable(node) != ESP_OK) {
        twai_node_delete(node);
        return NULL;
    }
    return node;
}

bool test_twai(void)
{
    const char *TN = "twai";
    static twai_test_ctx_t ctx;
    static const uint8_t payload[8] = { 0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x23, 0x45, 0x67 };
    static const struct { uint32_t id; bool ext, rtr; uint8_t len; } sent[] = {
        { 0x123, false, false, 8 },
        { 0x12345678, true, false, 3 },
        { 0x7FF, false, true, 0 },
    };
    bool ok = false;
    esp_err_t err;
    memset(&ctx, 0, sizeof(ctx));

    twai_node_handle_t node = twai_test_node(true, &ctx);
    if (!node) {
        FAIL_MSG(TN, "node bring-up");
        return false;
    }
    for (size_t i = 0; i < sizeof(sent) / sizeof(sent[0]); i++) {
        twai_frame_t tx = {
            .header = { .id = sent[i].id, .ide = sent[i].ext, .rtr = sent[i].rtr },
            .buffer = (uint8_t *)payload,
            .buffer_len = sent[i].len,
        };
        ctx.received = 0;
        memset(ctx.data, 0, sizeof(ctx.data));
        if ((err = twai_node_transmit(node, &tx, 500)) != ESP_OK ||
            (err = twai_node_transmit_wait_all_done(node, 500)) != ESP_OK) {
            FAIL_MSG(TN, "frame %u: %s", (unsigned)i, esp_err_to_name(err));
            goto out;
        }
        vTaskDelay(pdMS_TO_TICKS(10));
        const twai_frame_header_t *h = &ctx.frame.header;
        if (ctx.received != 1 || h->id != sent[i].id || h->ide != sent[i].ext || h->rtr != sent[i].rtr ||
            memcmp(ctx.data, payload, sent[i].len) != 0) {
            FAIL_MSG(TN, "frame %u came back as id 0x%" PRIx32 " ext %d rtr %d (%d received)", (unsigned)i,
                     (uint32_t)h->id, h->ide, h->rtr, ctx.received);
            goto out;
        }
    }
    twai_node_status_t status = { 0 };
    twai_node_get_info(node, &status, NULL);
    if (ctx.errors != 0 || status.tx_error_count != 0 || status.rx_error_count != 0) {
        FAIL_MSG(TN, "%d errors in loopback, TEC %u REC %u", ctx.errors, status.tx_error_count, status.rx_error_count);
        goto out;
    }
    twai_node_disable(node);
    twai_node_delete(node);

    /* Alone on the bus, with an acknowledge required. */
    node = twai_test_node(false, &ctx);
    if (!node) {
        FAIL_MSG(TN, "second node bring-up");
        return false;
    }
    twai_frame_t tx = { .header = { .id = 0x55 }, .buffer = (uint8_t *)payload, .buffer_len = 2 };
    ctx.received = 0;
    if ((err = twai_node_transmit(node, &tx, 500)) != ESP_OK) {
        FAIL_MSG(TN, "unacknowledged frame: %s", esp_err_to_name(err));
        goto out;
    }
    twai_node_transmit_wait_all_done(node, 500);
    vTaskDelay(pdMS_TO_TICKS(10));
    twai_node_get_info(node, &status, NULL);
    twai_error_flags_t flags = { .val = ctx.error_flags };
    if (ctx.errors != 1 || !flags.ack_err || status.tx_error_count != 8 || ctx.received != 0) {
        FAIL_MSG(TN, "no ACK: %d errors, flags 0x%" PRIx32 ", TEC %u, %d received", ctx.errors, ctx.error_flags,
                 status.tx_error_count, ctx.received);
        goto out;
    }
    ok = true;
out:
    twai_node_disable(node);
    twai_node_delete(node);
    return ok;
}
#endif /* EMU_TEST_TWAI */
