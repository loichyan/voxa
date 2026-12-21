#include "voxa_pjsip.h"

#include <pjmedia-videodev/videodev_imp.h>
#include <pjsua-lib/pjsua.h>
#include <stdio.h>

struct VoxaShim {
    voxa_event_cb on_event;
    voxa_frame_cb on_frame;
    void *user_data;
};

static int set_stub_error(char *err_buf, size_t err_cap) {
    if (err_buf != NULL && err_cap > 0) {
        snprintf(err_buf, err_cap, "WP-sip stub: voxa_pjsip.c not implemented");
    }
    return -1;
}

int voxa_shim_init(
    const VoxaShimConfig *cfg,
    voxa_event_cb on_event,
    voxa_frame_cb on_frame,
    void *user_data,
    VoxaShim **out_shim,
    char *out_local_uri,
    size_t local_uri_cap,
    char *err_buf,
    size_t err_cap
) {
    (void)cfg;
    (void)on_event;
    (void)on_frame;
    (void)user_data;
    (void)out_shim;
    if (out_local_uri != NULL && local_uri_cap > 0) {
        out_local_uri[0] = '\0';
    }
    return set_stub_error(err_buf, err_cap);
}

void voxa_shim_shutdown(VoxaShim *shim) {
    (void)shim;
}

int voxa_shim_dial(
    VoxaShim *shim,
    const char *target_uri,
    int with_video,
    char *err_buf,
    size_t err_cap
) {
    (void)shim;
    (void)target_uri;
    (void)with_video;
    return set_stub_error(err_buf, err_cap);
}

int voxa_shim_accept(
    VoxaShim *shim,
    int with_video,
    char *err_buf,
    size_t err_cap
) {
    (void)shim;
    (void)with_video;
    return set_stub_error(err_buf, err_cap);
}

int voxa_shim_hangup_or_reject(
    VoxaShim *shim,
    char *err_buf,
    size_t err_cap
) {
    (void)shim;
    return set_stub_error(err_buf, err_cap);
}

int voxa_shim_set_mic_muted(
    VoxaShim *shim,
    int muted,
    char *err_buf,
    size_t err_cap
) {
    (void)shim;
    (void)muted;
    return set_stub_error(err_buf, err_cap);
}

int voxa_shim_set_camera_enabled(
    VoxaShim *shim,
    int enabled,
    char *err_buf,
    size_t err_cap
) {
    (void)shim;
    (void)enabled;
    return set_stub_error(err_buf, err_cap);
}

int voxa_shim_send_message(
    VoxaShim *shim,
    const char *target_uri,
    const char *markdown,
    char *err_buf,
    size_t err_cap
) {
    (void)shim;
    (void)target_uri;
    (void)markdown;
    return set_stub_error(err_buf, err_cap);
}

int voxa_shim_poll(VoxaShim *shim, int timeout_ms) {
    (void)shim;
    (void)timeout_ms;
    return 0;
}
