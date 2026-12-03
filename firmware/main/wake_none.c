// Ohne Wake-Word: Gespräche nur per Taste oder über die Server-Website.
#include "sdkconfig.h"

#if CONFIG_IDA_WAKE_NONE

#include "wake.h"

const char *wake_name(void)
{
    return "none";
}

void wake_configure(afe_config_t *cfg, srmodel_list_t *models)
{
    cfg->wakenet_init = false;
}

void wake_attach(const esp_afe_sr_iface_t *afe, esp_afe_sr_data_t *data) {}

bool wake_detect(const afe_fetch_result_t *res)
{
    return false;
}

void wake_set_level(int level) {}
void wake_set_music(bool on) {}
void wake_pause(void) {}
void wake_resume(void) {}

#endif
