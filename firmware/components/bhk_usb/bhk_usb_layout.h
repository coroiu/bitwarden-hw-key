// USB device layout and HID callback routing for bhk_usb.c, kept free of
// ESP-IDF and FreeRTOS so host_test/ can compile it with TinyUSB's headers
// alone. Include from exactly one translation unit (static data).
#pragma once

#include <stdbool.h>
#include <stdint.h>

#include "bhk_usb.h"
#include "tusb.h"

// Duplicates of ESPRESSIF_VID and COMPOSITE_PID in device-link/src/usb.rs,
// which host tools match on. Change both together.
#define BHK_USB_VID 0x303A
#define BHK_USB_PID 0x4005
// Windows caches configuration descriptors per VID/PID/bcdDevice: bump when
// the descriptor set changes. 0x0101 added the keyboard interface.
#define BHK_USB_BCD_DEVICE 0x0101

#define BHK_USB_KBD_REPORT_SIZE 8

_Static_assert(CFG_TUD_HID_EP_BUFSIZE == BHK_USB_HID_REPORT_SIZE, "HID buffer must hold one report");
_Static_assert(CFG_TUD_HID == 2, "FIDO and keyboard HID instances");

// The keyboard is the LAST interface so that FIDO, CDC and their endpoints
// keep the numbers hosts and tools already know.
enum { ITF_CDC = 0, ITF_CDC_DATA, ITF_HID, ITF_KBD, ITF_COUNT };
enum { ITF_COUNT_NO_KBD = ITF_KBD };
enum { STR_LANGID = 0, STR_MANUFACTURER, STR_PRODUCT, STR_SERIAL, STR_CDC, STR_HID, STR_KBD, STR_COUNT };

#define EP_CDC_NOTIF 0x81
#define EP_CDC_OUT 0x02
#define EP_CDC_IN 0x82
#define EP_HID_OUT 0x03
#define EP_HID_IN 0x83
#define EP_KBD_IN 0x84
#define HID_POLL_INTERVAL_MS 5

// TinyUSB numbers HID instances in descriptor order.
#define BHK_HID_INSTANCE_FIDO 0
#define BHK_HID_INSTANCE_KBD 1

// FIDO: usage page 0xF1D0, usage 0x01, 64-byte input and output reports, no
// report id.
static const uint8_t s_hid_report_descriptor[] = {
    TUD_HID_REPORT_DESC_FIDO_U2F(BHK_USB_HID_REPORT_SIZE),
};

// Boot keyboard, no report id: report mode and boot mode share the 8-byte
// format. The LED output report arrives through SET_REPORT on the control
// pipe, so there is no OUT endpoint.
static const uint8_t s_kbd_report_descriptor[] = {
    TUD_HID_REPORT_DESC_KEYBOARD(),
};

static const tusb_desc_device_t s_device_descriptor = {
    .bLength = sizeof(tusb_desc_device_t),
    .bDescriptorType = TUSB_DESC_DEVICE,
    .bcdUSB = 0x0200,
    // Required for a device with an interface association descriptor.
    .bDeviceClass = TUSB_CLASS_MISC,
    .bDeviceSubClass = MISC_SUBCLASS_COMMON,
    .bDeviceProtocol = MISC_PROTOCOL_IAD,
    .bMaxPacketSize0 = CFG_TUD_ENDPOINT0_SIZE,
    .idVendor = BHK_USB_VID,
    .idProduct = BHK_USB_PID,
    .bcdDevice = BHK_USB_BCD_DEVICE,
    .iManufacturer = STR_MANUFACTURER,
    .iProduct = STR_PRODUCT,
    .iSerialNumber = STR_SERIAL,
    .bNumConfigurations = 1,
};

#define CONFIG_BASE_LEN (TUD_CONFIG_DESC_LEN + TUD_CDC_DESC_LEN + TUD_HID_INOUT_DESC_LEN)
#define CONFIG_KBD_LEN (CONFIG_BASE_LEN + TUD_HID_DESC_LEN)

#define BHK_CONFIG_HEAD(total_len, itf_count) \
    TUD_CONFIG_DESCRIPTOR(1, itf_count, 0, total_len, 0, 100), \
    TUD_CDC_DESCRIPTOR(ITF_CDC, STR_CDC, EP_CDC_NOTIF, 8, EP_CDC_OUT, EP_CDC_IN, CFG_TUD_CDC_EP_BUFSIZE), \
    TUD_HID_INOUT_DESCRIPTOR(ITF_HID, STR_HID, HID_ITF_PROTOCOL_NONE, sizeof(s_hid_report_descriptor), \
                             EP_HID_OUT, EP_HID_IN, BHK_USB_HID_REPORT_SIZE, HID_POLL_INTERVAL_MS)

// Without the keyboard: the same interfaces as before the keyboard existed.
static const uint8_t s_configuration_descriptor[] = {
    BHK_CONFIG_HEAD(CONFIG_BASE_LEN, ITF_COUNT_NO_KBD),
};

static const uint8_t s_configuration_descriptor_kbd[] = {
    BHK_CONFIG_HEAD(CONFIG_KBD_LEN, ITF_COUNT),
    TUD_HID_DESCRIPTOR(ITF_KBD, STR_KBD, HID_ITF_PROTOCOL_KEYBOARD, sizeof(s_kbd_report_descriptor),
                       EP_KBD_IN, BHK_USB_KBD_REPORT_SIZE, HID_POLL_INTERVAL_MS),
};

// --- HID callback routing ---------------------------------------------------
// Every tud_hid_* callback routes on the instance. The keyboard's LED report
// must never reach the CTAPHID queue.

typedef enum {
    BHK_SET_REPORT_DROP,
    BHK_SET_REPORT_FIDO,     // queue as a CTAPHID frame
    BHK_SET_REPORT_KBD_LEDS, // buffer[0] is the LED byte
} bhk_set_report_route_t;

static inline bhk_set_report_route_t bhk_route_set_report(uint8_t instance, bool is_output, uint16_t bufsize) {
    if (!is_output || bufsize == 0) {
        return BHK_SET_REPORT_DROP;
    }
    if (instance == BHK_HID_INSTANCE_FIDO) {
        return bufsize <= BHK_USB_HID_REPORT_SIZE ? BHK_SET_REPORT_FIDO : BHK_SET_REPORT_DROP;
    }
    if (instance == BHK_HID_INSTANCE_KBD) {
        return BHK_SET_REPORT_KBD_LEDS;
    }
    return BHK_SET_REPORT_DROP;
}

// FIDO has no control-pipe reports: zero length stalls. The keyboard answers
// with zeros (all keys up), never the last input report, which during a type
// holds a keystroke of the password.
static inline uint16_t bhk_route_get_report(uint8_t instance, uint8_t *buffer, uint16_t reqlen) {
    if (instance != BHK_HID_INSTANCE_KBD) {
        return 0;
    }
    const uint16_t len = reqlen < BHK_USB_KBD_REPORT_SIZE ? reqlen : BHK_USB_KBD_REPORT_SIZE;
    for (uint16_t i = 0; i < len; i++) {
        buffer[i] = 0;
    }
    return len;
}

static inline bool bhk_route_report_complete_kicks_fido(uint8_t instance) {
    return instance == BHK_HID_INSTANCE_FIDO;
}
