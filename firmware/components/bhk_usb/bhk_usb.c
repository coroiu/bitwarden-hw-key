// Composite USB device: a CDC-ACM pair (grouped by an IAD), one FIDO HID
// interface and an optional boot keyboard, on raw TinyUSB. See bhk_usb.h.
#include "bhk_usb.h"
#include "bhk_usb_layout.h"

#include <stdio.h>
#include <string.h>

#include "device/dcd.h"
#include "device/usbd_pvt.h"
#include "esp_mac.h"
#include "esp_private/usb_phy.h"
#include "freertos/FreeRTOS.h"
#include "freertos/queue.h"
#include "freertos/semphr.h"
#include "freertos/task.h"
#include "hal/usb_serial_jtag_ll.h"
#include "tusb.h"

#define TUD_TASK_STACK_BYTES 4096
#define TUD_TASK_PRIORITY 5
#define TUD_TASK_CORE 1
#define TUD_TASK_POLL_MS 10
#define HID_QUEUE_DEPTH 8
#define TASK_PING_PERIOD_MS 1000
// Duplicate of SAFE_MODE_TOUCH_BAUD in device-link/src/usb.rs.
#define BHK_USB_SAFE_MODE_BAUD 1200

// Descriptors, endpoint map and HID callback routing: bhk_usb_layout.h.

static char s_serial[13];

static const char *const s_strings[STR_COUNT] = {
    [STR_MANUFACTURER] = "bitwarden-hw-key",
    [STR_PRODUCT] = "Bitwarden Key",
    [STR_SERIAL] = s_serial,
    [STR_CDC] = "Bitwarden Key sync",
    [STR_HID] = "Bitwarden Key FIDO",
    [STR_KBD] = "Bitwarden Key keyboard",
};

// --- State -----------------------------------------------------------------

static usb_phy_handle_t s_phy;
static TaskHandle_t s_task;
static SemaphoreHandle_t s_task_done;
static SemaphoreHandle_t s_hid_tx_lock;
static QueueHandle_t s_hid_rx;
static QueueHandle_t s_hid_tx;
static volatile bool s_stop;
static volatile bool s_running;
static volatile bool s_keyboard; // started with the keyboard interface
static volatile uint8_t s_kbd_leds;
static volatile uint32_t s_bus_resets;
static volatile uint32_t s_task_beats;
static volatile bool s_ping_pending;
static volatile bool s_safe_mode_touched;
static TickType_t s_pinged_at;

// Hands the next queued input report to TinyUSB, if the endpoint is free.
// Called from the sender and from the TinyUSB task; the lock keeps reports in
// order, and a report leaves the queue only once TinyUSB has taken it.
static void hid_tx_kick(void) {
    uint8_t report[BHK_USB_HID_REPORT_SIZE];

    xSemaphoreTake(s_hid_tx_lock, portMAX_DELAY);
    if (tud_hid_n_ready(BHK_HID_INSTANCE_FIDO) && xQueuePeek(s_hid_tx, report, 0) == pdTRUE &&
        tud_hid_n_report(BHK_HID_INSTANCE_FIDO, 0, report, sizeof(report))) {
        xQueueReceive(s_hid_tx, report, 0);
    }
    xSemaphoreGive(s_hid_tx_lock);
}

// --- TinyUSB callbacks -----------------------------------------------------

uint8_t const *tud_descriptor_device_cb(void) {
    return (uint8_t const *)&s_device_descriptor;
}

uint8_t const *tud_descriptor_configuration_cb(uint8_t index) {
    (void)index;
    return s_keyboard ? s_configuration_descriptor_kbd : s_configuration_descriptor;
}

uint16_t const *tud_descriptor_string_cb(uint8_t index, uint16_t langid) {
    (void)langid;
    static uint16_t descriptor[32];
    size_t count = 0;

    if (index == STR_LANGID) {
        descriptor[1] = 0x0409; // English (US)
        count = 1;
    } else {
        if (index >= STR_COUNT) {
            return NULL;
        }
        const char *text = s_strings[index];
        while (text[count] != '\0' && count < TU_ARRAY_SIZE(descriptor) - 1) {
            descriptor[1 + count] = (uint8_t)text[count];
            count++;
        }
    }

    descriptor[0] = (uint16_t)((TUSB_DESC_STRING << 8) | (2 * count + 2));
    return descriptor;
}

uint8_t const *tud_hid_descriptor_report_cb(uint8_t instance) {
    return instance == BHK_HID_INSTANCE_KBD ? s_kbd_report_descriptor : s_hid_report_descriptor;
}

uint16_t tud_hid_get_report_cb(uint8_t instance, uint8_t report_id, hid_report_type_t report_type,
                               uint8_t *buffer, uint16_t reqlen) {
    (void)report_id;
    (void)report_type;
    // Never the last input report: during a type it holds a keystroke.
    return bhk_route_get_report(instance, buffer, reqlen);
}

void tud_hid_set_report_cb(uint8_t instance, uint8_t report_id, hid_report_type_t report_type,
                           uint8_t const *buffer, uint16_t bufsize) {
    (void)report_id;
    switch (bhk_route_set_report(instance, report_type == HID_REPORT_TYPE_OUTPUT, bufsize)) {
    case BHK_SET_REPORT_FIDO: {
        uint8_t report[BHK_USB_HID_REPORT_SIZE] = {0};
        memcpy(report, buffer, bufsize);
        // Never block the TinyUSB task: a full queue drops the report, and the
        // CTAPHID layer above times the transaction out.
        xQueueSend(s_hid_rx, report, 0);
        break;
    }
    case BHK_SET_REPORT_KBD_LEDS:
        s_kbd_leds = buffer[0];
        break;
    case BHK_SET_REPORT_DROP:
        break;
    }
}

void tud_hid_report_complete_cb(uint8_t instance, uint8_t const *report, uint16_t len) {
    (void)report;
    (void)len;
    if (bhk_route_report_complete_kicks_fido(instance)) {
        hid_tx_kick();
    }
}

// A new host session must not see reports from the previous one.
void tud_mount_cb(void) {
    xQueueReset(s_hid_rx);
    xQueueReset(s_hid_tx);
    s_kbd_leds = 0;
}

void tud_resume_cb(void) {
    hid_tx_kick();
}

void tud_cdc_line_coding_cb(uint8_t itf, cdc_line_coding_t const *coding) {
    (void)itf;
    if (coding->bit_rate == BHK_USB_SAFE_MODE_BAUD) {
        s_safe_mode_touched = true;
    }
}

// Runs in interrupt context for bus events.
void tud_event_hook_cb(uint8_t rhport, uint32_t eventid, bool in_isr) {
    (void)rhport;
    (void)in_isr;
    if (eventid == DCD_EVENT_BUS_RESET) {
        s_bus_resets++;
    }
}

// --- API -------------------------------------------------------------------

// Runs in the TinyUSB task, from its event queue. A counter in the task's loop
// would not do: tud_task_ext only returns once the queue has been idle for its
// timeout, so steady traffic would look like a hang.
static void answer_ping(void *arg) {
    (void)arg;
    s_task_beats++;
    s_ping_pending = false;
}

static void tud_task_loop(void *arg) {
    (void)arg;
    while (!s_stop) {
        tud_task_ext(TUD_TASK_POLL_MS, false);
    }
    xSemaphoreGive(s_task_done);
    vTaskDelete(NULL);
}

// The pin routing lives in an RTC register that survives esp_restart, and
// usb_del_phy does not restore it.
static void select_usb_serial_jtag(void) {
    usb_serial_jtag_ll_phy_enable_external(false);
}

static void delete_phy(void) {
    usb_del_phy(s_phy);
    s_phy = NULL;
    select_usb_serial_jtag();
}

static bool create_sync_objects(void) {
    if (s_task_done == NULL) {
        s_task_done = xSemaphoreCreateBinary();
    }
    if (s_hid_tx_lock == NULL) {
        s_hid_tx_lock = xSemaphoreCreateMutex();
    }
    if (s_hid_rx == NULL) {
        s_hid_rx = xQueueCreate(HID_QUEUE_DEPTH, BHK_USB_HID_REPORT_SIZE);
    }
    if (s_hid_tx == NULL) {
        s_hid_tx = xQueueCreate(HID_QUEUE_DEPTH, BHK_USB_HID_REPORT_SIZE);
    }
    return s_task_done != NULL && s_hid_tx_lock != NULL && s_hid_rx != NULL && s_hid_tx != NULL;
}

bool bhk_usb_start(bool keyboard) {
    if (s_phy != NULL || !create_sync_objects()) {
        return false;
    }
    s_keyboard = keyboard;
    s_kbd_leds = 0;

    uint8_t mac[6] = {0};
    esp_efuse_mac_get_default(mac); // read only; all zeros if it fails
    snprintf(s_serial, sizeof(s_serial), "%02X%02X%02X%02X%02X%02X",
             mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);

    // Software PHY selection: no eFuse is involved.
    const usb_phy_config_t phy_config = {
        .controller = USB_PHY_CTRL_OTG,
        .target = USB_PHY_TARGET_INT,
        .otg_mode = USB_OTG_MODE_DEVICE,
    };
    if (usb_new_phy(&phy_config, &s_phy) != ESP_OK) {
        s_phy = NULL;
        select_usb_serial_jtag();
        return false;
    }

    s_stop = false;
    s_bus_resets = 0;
    s_task_beats = 0;
    s_ping_pending = false;
    s_safe_mode_touched = false;
    s_pinged_at = xTaskGetTickCount() - pdMS_TO_TICKS(TASK_PING_PERIOD_MS);
    const tusb_rhport_init_t init = {.role = TUSB_ROLE_DEVICE, .speed = TUSB_SPEED_FULL};
    if (!tusb_init(0, &init)) {
        delete_phy();
        return false;
    }
    if (xTaskCreatePinnedToCore(tud_task_loop, "bhk_tud", TUD_TASK_STACK_BYTES, NULL,
                                TUD_TASK_PRIORITY, &s_task, TUD_TASK_CORE) != pdPASS) {
        tusb_deinit(0);
        delete_phy();
        return false;
    }
    s_running = true;
    return true;
}

void bhk_usb_stop_to_jtag(void) {
    if (s_running) {
        s_running = false;
        tud_disconnect();
        vTaskDelay(pdMS_TO_TICKS(100)); // long enough for the host to notice
        s_stop = true;
        if (xSemaphoreTake(s_task_done, pdMS_TO_TICKS(500)) != pdTRUE) {
            vTaskDelete(s_task);
        }
        s_task = NULL;
        tusb_deinit(0);
        delete_phy();
    } else {
        select_usb_serial_jtag();
    }
}

bool bhk_usb_mounted(void) {
    return s_running && tud_mounted();
}

bool bhk_usb_suspended(void) {
    return s_running && tud_suspended();
}

uint32_t bhk_usb_bus_reset_count(void) {
    return s_bus_resets;
}

void bhk_usb_task_ping(void) {
    const TickType_t now = xTaskGetTickCount();
    if (!s_running || s_ping_pending || now - s_pinged_at < pdMS_TO_TICKS(TASK_PING_PERIOD_MS)) {
        return;
    }
    s_pinged_at = now;
    s_ping_pending = true;
    usbd_defer_func(answer_ping, NULL, false);
}

uint32_t bhk_usb_task_beats(void) {
    return s_task_beats;
}

bool bhk_usb_safe_mode_touched(void) {
    return s_safe_mode_touched;
}

size_t bhk_usb_cdc_read(uint8_t *buf, size_t len) {
    if (!s_running || tud_cdc_available() == 0) {
        return 0;
    }
    return tud_cdc_read(buf, len);
}

size_t bhk_usb_cdc_write(const uint8_t *buf, size_t len, uint32_t timeout_ms) {
    if (!s_running) {
        return 0;
    }
    const TickType_t start = xTaskGetTickCount();
    const TickType_t timeout = pdMS_TO_TICKS(timeout_ms);
    size_t written = 0;

    while (written < len && tud_ready()) {
        written += tud_cdc_write(buf + written, len - written);
        tud_cdc_write_flush();
        if (written < len) {
            if (xTaskGetTickCount() - start >= timeout) {
                break;
            }
            vTaskDelay(1);
        }
    }
    return written;
}

bool bhk_usb_cdc_dtr(void) {
    return s_running && tud_cdc_connected();
}

bool bhk_usb_hid_recv(uint8_t *buf64, uint32_t timeout_ms) {
    if (!s_running) {
        return false;
    }
    return xQueueReceive(s_hid_rx, buf64, pdMS_TO_TICKS(timeout_ms)) == pdTRUE;
}

bool bhk_usb_hid_send(const uint8_t *buf64, uint32_t timeout_ms) {
    if (!s_running || !tud_mounted()) {
        return false;
    }
    if (xQueueSend(s_hid_tx, buf64, pdMS_TO_TICKS(timeout_ms)) != pdTRUE) {
        return false;
    }
    hid_tx_kick();
    return true;
}

bool bhk_usb_kbd_send(const uint8_t *report8) {
    if (!s_running || !s_keyboard || !tud_hid_n_ready(BHK_HID_INSTANCE_KBD)) {
        return false;
    }
    return tud_hid_n_report(BHK_HID_INSTANCE_KBD, 0, report8, 8);
}

uint8_t bhk_usb_kbd_leds(void) {
    return s_kbd_leds;
}

bool bhk_usb_kbd_present(void) {
    return s_running && s_keyboard;
}
