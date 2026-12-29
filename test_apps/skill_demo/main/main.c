/*
 * SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
 *
 * SPDX-License-Identifier: Apache-2.0
 */

/* The firmware the agent skills under skills/ are shown on.
 *
 * It has one of everything a skill needs to demonstrate: a console that
 * answers commands, a command with a bug that crashes, a command that burns
 * CPU in one function, a button on GPIO 9, and a Wi-Fi station with an HTTP
 * server. Every line it prints starts with the name of the thing that spoke,
 * so a run script can wait for it.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "freertos/queue.h"
#include "driver/gpio.h"
#include "driver/uart.h"
#include "driver/uart_vfs.h"
#include "esp_event.h"
#include "esp_http_server.h"
#include "esp_netif.h"
#include "esp_timer.h"
#include "esp_wifi.h"
#include "nvs_flash.h"

#define BUTTON_GPIO 9
#define WIFI_SSID "myssid"
#define WIFI_PASSWORD "mypassword"

static QueueHandle_t edges;
static int presses;
static int requests;

struct setting {
    const char *key;
    const char *value;
};

static const struct setting settings[] = {
    { "wifi", "on" },
    { "led", "off" },
};

static const struct setting *find_setting(const char *key)
{
    for (size_t i = 0; i < sizeof(settings) / sizeof(settings[0]); i++) {
        if (strcmp(settings[i].key, key) == 0) {
            return &settings[i];
        }
    }
    return NULL;
}

/* The bug the debug skill finds: a key that is not in the table gives NULL,
 * and nothing checks it. */
static void print_setting(const char *key)
{
    const struct setting *s = find_setting(key);
    printf("lookup: %s=%s\n", key, s->value);
}

/* Where the profile skill finds the time going. */
static uint32_t checksum_block(uint32_t seed)
{
    uint32_t sum = seed;
    for (int i = 0; i < 4096; i++) {
        sum = sum * 1664525u + 1013904223u;
        sum ^= sum >> 13;
    }
    return sum;
}

static void spin_task(void *arg)
{
    int ms = (int)(intptr_t)arg;
    int64_t end = esp_timer_get_time() + (int64_t)ms * 1000;
    uint32_t sum = 0;
    while (esp_timer_get_time() < end) {
        sum = checksum_block(sum);
    }
    printf("spin: done sum=%08x\n", (unsigned)sum);
    vTaskDelete(NULL);
}

static void IRAM_ATTR on_edge(void *arg)
{
    int level = gpio_get_level(BUTTON_GPIO);
    xQueueSendFromISR(edges, &level, NULL);
}

static void button_task(void *arg)
{
    int level;
    for (;;) {
        if (xQueueReceive(edges, &level, portMAX_DELAY) == pdTRUE && level == 0) {
            printf("presses: %d\n", ++presses);
        }
    }
}

static esp_err_t hello_get(httpd_req_t *req)
{
    char body[32];
    int n = snprintf(body, sizeof(body), "hello %d\n", ++requests);
    return httpd_resp_send(req, body, n);
}

static void on_got_ip(void *arg, esp_event_base_t base, int32_t id, void *data)
{
    const ip_event_got_ip_t *event = data;
    static httpd_handle_t server;
    if (server == NULL) {
        httpd_config_t config = HTTPD_DEFAULT_CONFIG();
        const httpd_uri_t hello = { .uri = "/hello", .method = HTTP_GET, .handler = hello_get };
        ESP_ERROR_CHECK(httpd_start(&server, &config));
        ESP_ERROR_CHECK(httpd_register_uri_handler(server, &hello));
    }
    printf("net: got ip " IPSTR "\n", IP2STR(&event->ip_info.ip));
}

static void on_wifi(void *arg, esp_event_base_t base, int32_t id, void *data)
{
    if (id == WIFI_EVENT_STA_START || id == WIFI_EVENT_STA_DISCONNECTED) {
        esp_wifi_connect();
    }
}

static void start_wifi(void)
{
    ESP_ERROR_CHECK(esp_netif_init());
    ESP_ERROR_CHECK(esp_event_loop_create_default());
    esp_netif_create_default_wifi_sta();
    wifi_init_config_t init = WIFI_INIT_CONFIG_DEFAULT();
    ESP_ERROR_CHECK(esp_wifi_init(&init));
    ESP_ERROR_CHECK(esp_event_handler_register(WIFI_EVENT, ESP_EVENT_ANY_ID, on_wifi, NULL));
    ESP_ERROR_CHECK(esp_event_handler_register(IP_EVENT, IP_EVENT_STA_GOT_IP, on_got_ip, NULL));
    wifi_config_t config = { .sta = { .ssid = WIFI_SSID, .password = WIFI_PASSWORD } };
    ESP_ERROR_CHECK(esp_wifi_set_mode(WIFI_MODE_STA));
    ESP_ERROR_CHECK(esp_wifi_set_config(WIFI_IF_STA, &config));
    ESP_ERROR_CHECK(esp_wifi_start());
}

/* The leak the heap skill finds: the old note is never freed. */
static char *last_note;
static int notes;

static void save_note(const char *text)
{
    last_note = strdup(text);
    printf("note: saved %d\n", ++notes);
}

static void run_command(char *line)
{
    char *arg = strchr(line, ' ');
    if (arg != NULL) {
        *arg++ = '\0';
    }
    if (strcmp(line, "status") == 0) {
        printf("status: ok presses=%d requests=%d\n", presses, requests);
    } else if (strcmp(line, "lookup") == 0 && arg != NULL) {
        print_setting(arg);
    } else if (strcmp(line, "spin") == 0 && arg != NULL) {
        xTaskCreate(spin_task, "spin", 4096, (void *)(intptr_t)atoi(arg), 4, NULL);
    } else if (strcmp(line, "note") == 0 && arg != NULL) {
        save_note(arg);
    } else if (line[0] != '\0') {
        printf("demo: unknown command '%s'\n", line);
    }
}

void app_main(void)
{
    esp_err_t err = nvs_flash_init();
    if (err == ESP_ERR_NVS_NO_FREE_PAGES || err == ESP_ERR_NVS_NEW_VERSION_FOUND) {
        ESP_ERROR_CHECK(nvs_flash_erase());
        err = nvs_flash_init();
    }
    ESP_ERROR_CHECK(err);

    edges = xQueueCreate(8, sizeof(int));
    gpio_config_t button = {
        .pin_bit_mask = 1ULL << BUTTON_GPIO,
        .mode = GPIO_MODE_INPUT,
        .pull_up_en = GPIO_PULLUP_ENABLE,
        .intr_type = GPIO_INTR_ANYEDGE,
    };
    ESP_ERROR_CHECK(gpio_config(&button));
    ESP_ERROR_CHECK(gpio_install_isr_service(0));
    ESP_ERROR_CHECK(gpio_isr_handler_add(BUTTON_GPIO, on_edge, NULL));
    xTaskCreate(button_task, "button", 3072, NULL, 5, NULL);

    /* A console that blocks in fgets() for a whole line. */
    ESP_ERROR_CHECK(uart_driver_install(UART_NUM_0, 512, 0, 0, NULL, 0));
    uart_vfs_dev_use_driver(UART_NUM_0);
    uart_vfs_dev_port_set_rx_line_endings(UART_NUM_0, ESP_LINE_ENDINGS_LF);
    setvbuf(stdout, NULL, _IOLBF, 0);

    start_wifi();
    printf("demo: ready\n");

    char line[64];
    for (;;) {
        if (fgets(line, sizeof(line), stdin) != NULL) {
            line[strcspn(line, "\r\n")] = '\0';
            run_command(line);
        }
    }
}
