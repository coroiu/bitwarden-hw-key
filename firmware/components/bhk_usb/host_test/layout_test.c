// Host checks of the descriptor layout and HID callback routing.
#include <stdio.h>
#include <string.h>

#include "bhk_usb_layout.h"

static int failures;
#define CHECK(cond) \
    do { \
        if (!(cond)) { \
            printf("FAIL line %d: %s\n", __LINE__, #cond); \
            failures++; \
        } \
    } while (0)

// Walks a configuration descriptor, checking it is well formed. Records the
// interfaces and endpoints found.
typedef struct {
    int interfaces;
    uint8_t itf_numbers[8];
    uint8_t itf_class[8];
    uint8_t itf_subclass[8];
    uint8_t itf_protocol[8];
    int endpoints;
    uint8_t ep_addr[16];
    uint8_t ep_size[16];
    uint8_t ep_interval[16];
    uint8_t ep_owner[16];
} walk_t;

static void walk(const uint8_t *d, size_t len, walk_t *w) {
    memset(w, 0, sizeof(*w));
    CHECK(d[0] == 9 && d[1] == TUSB_DESC_CONFIGURATION);
    CHECK((size_t)(d[2] | (d[3] << 8)) == len);
    size_t off = 0;
    while (off < len) {
        const uint8_t blen = d[off];
        CHECK(blen >= 2 && off + blen <= len);
        if (d[off + 1] == TUSB_DESC_INTERFACE) {
            int i = w->interfaces++;
            w->itf_numbers[i] = d[off + 2];
            w->itf_class[i] = d[off + 5];
            w->itf_subclass[i] = d[off + 6];
            w->itf_protocol[i] = d[off + 7];
        } else if (d[off + 1] == TUSB_DESC_ENDPOINT) {
            int e = w->endpoints++;
            w->ep_addr[e] = d[off + 2];
            w->ep_size[e] = d[off + 4];
            w->ep_interval[e] = d[off + 6];
            w->ep_owner[e] = d[off + 2];
        }
        off += blen;
    }
    CHECK(off == len);
}

static int has_ep(const walk_t *w, uint8_t addr) {
    for (int i = 0; i < w->endpoints; i++) {
        if (w->ep_addr[i] == addr) {
            return 1;
        }
    }
    return 0;
}

int main(void) {
    walk_t w;

    // Device descriptor.
    CHECK(s_device_descriptor.bcdDevice == 0x0101);
    CHECK(s_device_descriptor.idVendor == 0x303A && s_device_descriptor.idProduct == 0x4005);

    // Without the keyboard: three interfaces, EPs 81 02 82 03 83.
    walk(s_configuration_descriptor, sizeof(s_configuration_descriptor), &w);
    CHECK(s_configuration_descriptor[4] == 3); // bNumInterfaces
    CHECK(w.interfaces == 3 && w.endpoints == 5);
    CHECK(!has_ep(&w, 0x84));

    // With the keyboard: ITF 3 last, boot keyboard, EP 0x84 IN, 8 B, 5 ms.
    walk(s_configuration_descriptor_kbd, sizeof(s_configuration_descriptor_kbd), &w);
    CHECK(s_configuration_descriptor_kbd[4] == 4);
    CHECK(w.interfaces == 4 && w.endpoints == 6);
    CHECK(w.itf_numbers[3] == 3 && ITF_KBD == 3);
    CHECK(w.itf_class[3] == TUSB_CLASS_HID);
    CHECK(w.itf_subclass[3] == HID_SUBCLASS_BOOT);
    CHECK(w.itf_protocol[3] == HID_ITF_PROTOCOL_KEYBOARD);
    CHECK(w.ep_addr[5] == 0x84 && w.ep_size[5] == 8 && w.ep_interval[5] == 5);
    // Unchanged interfaces and endpoints, in order.
    CHECK(w.itf_numbers[0] == 0 && w.itf_numbers[1] == 1 && w.itf_numbers[2] == 2);
    CHECK(w.itf_class[2] == TUSB_CLASS_HID && w.itf_subclass[2] == 0 && w.itf_protocol[2] == 0);
    CHECK(w.ep_addr[0] == 0x81 && w.ep_addr[1] == 0x02 && w.ep_addr[2] == 0x82);
    CHECK(w.ep_addr[3] == 0x03 && w.ep_addr[4] == 0x83 && w.ep_size[3] == 64 && w.ep_size[4] == 64);
    // The prefix of the keyboard configuration is the plain one, past the header.
    CHECK(memcmp(s_configuration_descriptor + 9, s_configuration_descriptor_kbd + 9,
                 sizeof(s_configuration_descriptor) - 9) == 0);
    // At most 5 IN endpoints besides EP0 on the ESP32-S3.
    int ins = 0;
    for (int i = 0; i < w.endpoints; i++) {
        ins += (w.ep_addr[i] & 0x80) != 0;
    }
    CHECK(ins == 4);

    // Report descriptors: keyboard has no report id, 8-byte input, 1-byte LED output.
    CHECK(sizeof(s_kbd_report_descriptor) > 0);
    int has_report_id = 0;
    for (size_t i = 0; i < sizeof(s_kbd_report_descriptor);) {
        const uint8_t prefix = s_kbd_report_descriptor[i];
        has_report_id |= prefix == 0x85; // Global item: Report ID
        i += 1 + ((prefix & 3) == 3 ? 4 : (prefix & 3));
    }
    CHECK(!has_report_id);

    // set_report routing: LED report never reaches the FIDO queue.
    CHECK(bhk_route_set_report(BHK_HID_INSTANCE_KBD, true, 1) == BHK_SET_REPORT_KBD_LEDS);
    CHECK(bhk_route_set_report(BHK_HID_INSTANCE_KBD, true, 64) != BHK_SET_REPORT_FIDO);
    CHECK(bhk_route_set_report(BHK_HID_INSTANCE_KBD, false, 1) == BHK_SET_REPORT_DROP);
    CHECK(bhk_route_set_report(BHK_HID_INSTANCE_FIDO, true, 64) == BHK_SET_REPORT_FIDO);
    CHECK(bhk_route_set_report(BHK_HID_INSTANCE_FIDO, true, 1) == BHK_SET_REPORT_FIDO);
    CHECK(bhk_route_set_report(BHK_HID_INSTANCE_FIDO, true, 65) == BHK_SET_REPORT_DROP);
    CHECK(bhk_route_set_report(BHK_HID_INSTANCE_FIDO, true, 0) == BHK_SET_REPORT_DROP);
    CHECK(bhk_route_set_report(BHK_HID_INSTANCE_FIDO, false, 64) == BHK_SET_REPORT_DROP);
    CHECK(bhk_route_set_report(2, true, 8) == BHK_SET_REPORT_DROP);

    // get_report: keyboard returns zeros (even over a dirty buffer), FIDO stalls.
    uint8_t buf[16];
    memset(buf, 0xAA, sizeof(buf));
    CHECK(bhk_route_get_report(BHK_HID_INSTANCE_KBD, buf, 16) == 8);
    for (int i = 0; i < 8; i++) {
        CHECK(buf[i] == 0);
    }
    CHECK(buf[8] == 0xAA);
    memset(buf, 0xAA, sizeof(buf));
    CHECK(bhk_route_get_report(BHK_HID_INSTANCE_KBD, buf, 3) == 3);
    CHECK(buf[2] == 0 && buf[3] == 0xAA);
    CHECK(bhk_route_get_report(BHK_HID_INSTANCE_FIDO, buf, 16) == 0);

    // Completion kicks the FIDO queue only for the FIDO instance.
    CHECK(bhk_route_report_complete_kicks_fido(BHK_HID_INSTANCE_FIDO));
    CHECK(!bhk_route_report_complete_kicks_fido(BHK_HID_INSTANCE_KBD));

    if (failures == 0) {
        printf("bhk_usb layout: all checks passed\n");
    }
    return failures != 0;
}
