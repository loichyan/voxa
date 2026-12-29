#ifndef VOXA_PJSIP_H
#define VOXA_PJSIP_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct VoxaShim VoxaShim;

enum {
    VOXA_EV_REG_STATE        = 1,
    VOXA_EV_INCOMING_CALL    = 2,
    VOXA_EV_CALL_STATE       = 3,
    VOXA_EV_CALL_ENDED       = 4,
    VOXA_EV_BUSY_REJECTED    = 5,
    VOXA_EV_MESSAGE_RECEIVED = 6,
    VOXA_EV_MESSAGE_STATUS   = 7,
    VOXA_EV_ERROR            = 8,
};

enum {
    VOXA_REG_DISABLED    = 0,
    VOXA_REG_REGISTERING = 1,
    VOXA_REG_REGISTERED  = 2,
    VOXA_REG_FAILED      = 3,
};

enum {
    VOXA_CALL_IDLE      = 0,
    VOXA_CALL_DIALING   = 1,
    VOXA_CALL_RINGING   = 2,
    VOXA_CALL_CONFIRMED = 3,
};

enum {
    VOXA_SLOT_LOCAL  = 0,
    VOXA_SLOT_REMOTE = 1,
};

enum {
    VOXA_TRANSPORT_AUTO = 0,
    VOXA_TRANSPORT_UDP  = 1,
    VOXA_TRANSPORT_TCP  = 2,
};

typedef struct VoxaShimConfig {
    const char *display_name;
    uint16_t bind_port;
    int transport_mode;
    int is_registrar;
    const char *domain;
    const char *username;
    const char *password;
    int null_audio;
    int colorbar_video;
    int video_enabled;
    int ice_enabled;
    const char *stun_server;
} VoxaShimConfig;

/*
 * Invoked from internal PJSIP threads; implementations must be non-blocking
 * and must never call back into voxa_shim_* synchronously.
 * All pointer arguments are only valid for the duration of the callback.
 */
typedef void (*voxa_event_cb)(
    void *user_data,
    int event_kind,
    int code,
    int flag_a,
    int flag_b,
    const char *peer_or_target,
    const char *text
);

/*
 * Invoked from PJMEDIA video render threads with planar I420 buffers.
 * Implementations must copy pixel planes before returning and must not block.
 */
typedef void (*voxa_frame_cb)(
    void *user_data,
    int slot_kind,
    uint32_t width,
    uint32_t height,
    const uint8_t *y_plane,
    const uint8_t *u_plane,
    const uint8_t *v_plane,
    size_t y_stride,
    size_t u_stride,
    size_t v_stride
);

/*
 * All voxa_shim_* functions below must be called exclusively from a single
 * pinned OS thread (SipActor). pjsua is a process-global singleton; callers
 * must finish voxa_shim_shutdown before invoking voxa_shim_init again.
 */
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
);

void voxa_shim_shutdown(VoxaShim *shim);

int voxa_shim_dial(
    VoxaShim *shim,
    const char *target_uri,
    int with_video,
    char *err_buf,
    size_t err_cap
);

int voxa_shim_accept(
    VoxaShim *shim,
    int with_video,
    char *err_buf,
    size_t err_cap
);

int voxa_shim_hangup_or_reject(
    VoxaShim *shim,
    char *err_buf,
    size_t err_cap
);

int voxa_shim_set_mic_muted(
    VoxaShim *shim,
    int muted,
    char *err_buf,
    size_t err_cap
);

int voxa_shim_set_camera_enabled(
    VoxaShim *shim,
    int enabled,
    char *err_buf,
    size_t err_cap
);

int voxa_shim_send_message(
    VoxaShim *shim,
    const char *target_uri,
    const char *markdown,
    char *err_buf,
    size_t err_cap
);

int voxa_shim_poll(VoxaShim *shim, int timeout_ms);

#ifdef __cplusplus
}
#endif

#endif /* VOXA_PJSIP_H */
