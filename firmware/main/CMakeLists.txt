# Eigenes Wake-Word „Hey Stella“ (models/stella.tflite, aus tools/wakeword). Ohne die Datei wird ohne gebaut (siehe own_wake.h)
set(own_model "${CMAKE_CURRENT_LIST_DIR}/../models/stella.tflite")
if(EXISTS "${own_model}")
    set(own_embed "${own_model}")
endif()
# Stopp-Wort „Stella stopp / Stopp Stella / Stella aus“ (models/stella-stop.tflite): bricht ab, was gerade läuft
set(stop_model "${CMAKE_CURRENT_LIST_DIR}/../models/stella-stop.tflite")
if(EXISTS "${stop_model}")
    list(APPEND own_embed "${stop_model}")
endif()

idf_component_register(
    SRCS "main.c" "board.c" "settings.c" "net.c" "link.c" "player.c" "audio_in.c" "wake_wakenet.c" "wake_none.c" "own_wake.cpp" "usbcfg.c" "linkusb.c"
    INCLUDE_DIRS "."
    PRIV_REQUIRES esp_driver_gpio esp_driver_i2c esp_driver_i2s esp_driver_usb_serial_jtag esp_wifi esp_netif esp_event esp_http_server esp_timer
                  esp_app_format nvs_flash json lwip mbedtls
    EMBED_FILES ${own_embed}
)

if(EXISTS "${own_model}")
    # Schwelle in %, ab der es auslöst (Standard, Stufe 0)
    set(IDA_OWN_WAKE_CUTOFF 90 CACHE STRING "Schwelle des eigenen Wake-Words in Prozent")
    target_compile_definitions(${COMPONENT_LIB} PRIVATE IDA_OWN_WAKE=1 IDA_OWN_WAKE_CUTOFF=${IDA_OWN_WAKE_CUTOFF})
endif()
if(EXISTS "${stop_model}")
    # Das Stopp-Wort hört nur, solange etwas läuft (Antwort, Musik, Wecker): da darf es empfindlicher sein
    set(IDA_STOP_WORD_CUTOFF 80 CACHE STRING "Schwelle des Stopp-Worts in Prozent")
    target_compile_definitions(${COMPONENT_LIB} PRIVATE IDA_STOP_WORD=1 IDA_STOP_WORD_CUTOFF=${IDA_STOP_WORD_CUTOFF})
endif()
