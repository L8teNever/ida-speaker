idf_component_register(
    SRCS "main.c" "board.c" "settings.c" "net.c" "link.c" "player.c" "audio_in.c" "wake_wakenet.c" "wake_none.c" "usbcfg.c"
    INCLUDE_DIRS "."
    PRIV_REQUIRES esp_driver_gpio esp_driver_i2c esp_driver_i2s esp_driver_usb_serial_jtag esp_wifi esp_netif esp_event esp_http_server esp_timer
                  esp_app_format nvs_flash json lwip mbedtls
)
