idf_component_register(
    SRCS "bhk_usb.c"
    INCLUDE_DIRS "."
    PRIV_REQUIRES usb hal soc esp_hw_support espressif__tinyusb
)

# The TinyUSB component takes its configuration from the project: give it
# tusb_config.h.
idf_component_get_property(tusb_lib espressif__tinyusb COMPONENT_LIB)
target_include_directories(${tusb_lib} PRIVATE "${CMAKE_CURRENT_LIST_DIR}")
