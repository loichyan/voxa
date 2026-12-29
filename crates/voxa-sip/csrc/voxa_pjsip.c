#include "voxa_pjsip.h"

#include <pj/addr_resolv.h>
#include <pjmedia-videodev/videodev_imp.h>
#include <pjmedia/endpoint.h>
#include <pjmedia/format.h>
#include <pjmedia/sdp.h>
#include <pjsua-lib/pjsua.h>

#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define VOXA_DEFAULT_VIDEO_WIDTH   640
#define VOXA_DEFAULT_VIDEO_HEIGHT  480
#define VOXA_DEFAULT_VIDEO_FPS     30
#define VOXA_DEFAULT_VIDEO_CLOCK   90000
#define VOXA_MAX_CALLS             4
#define VOXA_LOCAL_DEV_INDEX       0
#define VOXA_REMOTE_DEV_INDEX      1
#define VOXA_VIDEO_DEV_COUNT       2
#define VOXA_VIDEO_DRIVER_NAME     "Voxa"

struct VoxaShim {
    voxa_event_cb on_event;
    voxa_frame_cb on_frame;
    void *user_data;

    pjsua_transport_id transport_id;
    pjsua_transport_id tcp_transport_id;
    pjsua_acc_id acc_id;
    pjsua_call_id active_call_id;

    pjmedia_vid_dev_index local_rend_id;
    pjmedia_vid_dev_index remote_rend_id;
    pjmedia_vid_dev_index cap_dev_id;

    int mic_muted;
    int camera_enabled;
    int video_enabled;
    int is_registrar;
    int ice_enabled;
    int transport_mode;

    char display_name[256];
    char local_uri[256];
    char remote_pai_name[256];

    pjsua_call_id last_state_call_id;
    int last_state_phase;
    int last_state_has_video;
    char last_state_peer[512];
};

typedef struct voxa_vid_factory {
    pjmedia_vid_dev_factory base;
    pj_pool_t *pool;
    pj_pool_factory *pf;
    pjmedia_vid_dev_info dev_info[VOXA_VIDEO_DEV_COUNT];
} voxa_vid_factory;

typedef struct voxa_vid_stream {
    pjmedia_vid_dev_stream base;
    pjmedia_vid_dev_param param;
    pj_pool_t *pool;
    int slot_kind;
    pj_timestamp ts;
    unsigned ts_inc;
} voxa_vid_stream;

static VoxaShim *g_shim = NULL;

static void set_error(char *err_buf, size_t err_cap, const char *fmt, ...) {
    va_list ap;

    if (err_buf == NULL || err_cap == 0) {
        return;
    }
    va_start(ap, fmt);
    vsnprintf(err_buf, err_cap, fmt, ap);
    va_end(ap);
    err_buf[err_cap - 1] = '\0';
}

static void set_status_error(char *err_buf, size_t err_cap, const char *prefix,
                             pj_status_t status) {
    char msg[PJ_ERR_MSG_SIZE];
    pj_str_t text;

    text = pj_strerror(status, msg, sizeof(msg));
    set_error(err_buf, err_cap, "%s: %.*s (status=%d)", prefix,
              (int)text.slen, text.ptr, status);
}

static void copy_string(char *dst, size_t cap, const char *src) {
    if (dst == NULL || cap == 0) {
        return;
    }
    if (src == NULL) {
        dst[0] = '\0';
        return;
    }
    snprintf(dst, cap, "%s", src);
    dst[cap - 1] = '\0';
}

static size_t utf8_char_len(const unsigned char *s) {
    if (s[0] < 0x80) {
        return 1;
    }
    if ((s[0] & 0xE0) == 0xC0 && s[1] != '\0') {
        return 2;
    }
    if ((s[0] & 0xF0) == 0xE0 && s[1] != '\0' && s[2] != '\0') {
        return 3;
    }
    if ((s[0] & 0xF8) == 0xF0 && s[1] != '\0' && s[2] != '\0' && s[3] != '\0') {
        return 4;
    }
    return 1;
}

static void format_name_addr(char *dst, size_t cap, const char *display_name,
                             const char *uri) {
    const unsigned char *p;
    char escaped[384];
    size_t out_len = 0;
    size_t uri_len;
    size_t max_name_bytes;

    if (dst == NULL || cap == 0) {
        return;
    }
    if (uri == NULL) {
        dst[0] = '\0';
        return;
    }
    uri_len = strlen(uri);
    if (display_name == NULL || cap <= uri_len + 6) {
        copy_string(dst, cap, uri);
        return;
    }

    max_name_bytes = cap - uri_len - 6;
    if (max_name_bytes >= sizeof(escaped)) {
        max_name_bytes = sizeof(escaped) - 1;
    }

    p = (const unsigned char *)display_name;
    while (*p != '\0') {
        size_t len = utf8_char_len(p);
        unsigned char b = p[0];
        size_t need;

        if (len == 1 && (b < 0x20 || b == 0x7f)) {
            p += 1;
            continue;
        }
        if (out_len == 0 && len == 1 && (b == ' ' || b == '\t')) {
            p += 1;
            continue;
        }

        need = (len == 1 && (b == '"' || b == '\\')) ? 2 : len;
        if (out_len + need > max_name_bytes) {
            break;
        }
        if (need == 2 && len == 1) {
            escaped[out_len++] = '\\';
            escaped[out_len++] = (char)b;
        } else {
            memcpy(escaped + out_len, p, len);
            out_len += len;
        }
        p += len;
    }

    while (out_len > 0 &&
           (escaped[out_len - 1] == ' ' || escaped[out_len - 1] == '\t')) {
        out_len--;
    }
    escaped[out_len] = '\0';

    if (out_len == 0) {
        copy_string(dst, cap, uri);
        return;
    }
    snprintf(dst, cap, "\"%s\" <%s>", escaped, uri);
    dst[cap - 1] = '\0';
}

static void emit_event_pjstr(VoxaShim *shim, int event_kind, int code,
                             int flag_a, int flag_b, const pj_str_t *peer,
                             const pj_str_t *text) {
    char *peer_buf = NULL;
    char *text_buf = NULL;

    if (shim == NULL || shim->on_event == NULL) {
        return;
    }
    if (peer != NULL && peer->slen > 0) {
        peer_buf = (char *)malloc((size_t)peer->slen + 1);
        if (peer_buf != NULL) {
            memcpy(peer_buf, peer->ptr, (size_t)peer->slen);
            peer_buf[peer->slen] = '\0';
        }
    }
    if (text != NULL && text->slen > 0) {
        text_buf = (char *)malloc((size_t)text->slen + 1);
        if (text_buf != NULL) {
            memcpy(text_buf, text->ptr, (size_t)text->slen);
            text_buf[text->slen] = '\0';
        }
    }

    shim->on_event(shim->user_data, event_kind, code, flag_a, flag_b,
                   peer_buf != NULL ? peer_buf : "",
                   text_buf != NULL ? text_buf : "");
    free(peer_buf);
    free(text_buf);
}

/* === Custom dual-sink video renderer factory === */

static pj_bool_t valid_i420_format(const pjmedia_format *fmt) {
    const pjmedia_video_format_detail *vfd;

    if (fmt == NULL || fmt->id != PJMEDIA_FORMAT_I420 ||
        fmt->type != PJMEDIA_TYPE_VIDEO ||
        fmt->detail_type != PJMEDIA_FORMAT_DETAIL_VIDEO) {
        return PJ_FALSE;
    }
    vfd = &fmt->det.vid;
    if (vfd->size.w == 0 || vfd->size.h == 0 ||
        (vfd->size.w & 1U) != 0 || (vfd->size.h & 1U) != 0) {
        return PJ_FALSE;
    }
    if (vfd->fps.num <= 0 || vfd->fps.denum <= 0) {
        return PJ_FALSE;
    }
    return PJ_TRUE;
}

static pj_status_t voxa_factory_init(pjmedia_vid_dev_factory *f);
static pj_status_t voxa_factory_destroy(pjmedia_vid_dev_factory *f);
static unsigned voxa_factory_get_dev_count(pjmedia_vid_dev_factory *f);
static pj_status_t voxa_factory_get_dev_info(pjmedia_vid_dev_factory *f,
                                             unsigned index,
                                             pjmedia_vid_dev_info *info);
static pj_status_t voxa_factory_default_param(pj_pool_t *pool,
                                              pjmedia_vid_dev_factory *f,
                                              unsigned index,
                                              pjmedia_vid_dev_param *param);
static pj_status_t voxa_factory_create_stream(
    pjmedia_vid_dev_factory *f,
    pjmedia_vid_dev_param *param,
    const pjmedia_vid_dev_cb *cb,
    void *user_data,
    pjmedia_vid_dev_stream **p_vid_strm);
static pj_status_t voxa_factory_refresh(pjmedia_vid_dev_factory *f);

static pj_status_t voxa_stream_get_param(pjmedia_vid_dev_stream *strm,
                                         pjmedia_vid_dev_param *param);
static pj_status_t voxa_stream_get_cap(pjmedia_vid_dev_stream *strm,
                                       pjmedia_vid_dev_cap cap,
                                       void *value);
static pj_status_t voxa_stream_set_cap(pjmedia_vid_dev_stream *strm,
                                       pjmedia_vid_dev_cap cap,
                                       const void *value);
static pj_status_t voxa_stream_start(pjmedia_vid_dev_stream *strm);
static pj_status_t voxa_stream_get_frame(pjmedia_vid_dev_stream *strm,
                                         pjmedia_frame *frame);
static pj_status_t voxa_stream_put_frame(pjmedia_vid_dev_stream *strm,
                                         const pjmedia_frame *frame);
static pj_status_t voxa_stream_stop(pjmedia_vid_dev_stream *strm);
static pj_status_t voxa_stream_destroy(pjmedia_vid_dev_stream *strm);

static pjmedia_vid_dev_factory_op voxa_factory_op = {
    &voxa_factory_init,
    &voxa_factory_destroy,
    &voxa_factory_get_dev_count,
    &voxa_factory_get_dev_info,
    &voxa_factory_default_param,
    &voxa_factory_create_stream,
    &voxa_factory_refresh
};

static pjmedia_vid_dev_stream_op voxa_stream_op = {
    &voxa_stream_get_param,
    &voxa_stream_get_cap,
    &voxa_stream_set_cap,
    &voxa_stream_start,
    &voxa_stream_get_frame,
    &voxa_stream_put_frame,
    &voxa_stream_stop,
    &voxa_stream_destroy
};

static pjmedia_vid_dev_factory *voxa_vid_factory_create(pj_pool_factory *pf) {
    voxa_vid_factory *vf;
    pj_pool_t *pool;

    if (pf == NULL) {
        return NULL;
    }
    pool = pj_pool_create(pf, "voxa-vid-factory", 1024, 1024, NULL);
    if (pool == NULL) {
        return NULL;
    }
    vf = PJ_POOL_ZALLOC_T(pool, voxa_vid_factory);
    vf->pf = pf;
    vf->pool = pool;
    vf->base.op = &voxa_factory_op;
    return &vf->base;
}

static pj_status_t voxa_factory_init(pjmedia_vid_dev_factory *f) {
    voxa_vid_factory *vf = (voxa_vid_factory *)f;
    unsigned i;

    for (i = 0; i < VOXA_VIDEO_DEV_COUNT; ++i) {
        pjmedia_vid_dev_info *info = &vf->dev_info[i];

        pj_bzero(info, sizeof(*info));
        pj_ansi_strxcpy(info->name,
                        i == VOXA_LOCAL_DEV_INDEX
                            ? "Voxa Local Preview Sink"
                            : "Voxa Remote Video Sink",
                        sizeof(info->name));
        pj_ansi_strxcpy(info->driver, VOXA_VIDEO_DRIVER_NAME,
                        sizeof(info->driver));
        info->dir = PJMEDIA_DIR_RENDER;
        info->has_callback = PJ_FALSE;
        info->caps = PJMEDIA_VID_DEV_CAP_FORMAT |
                     PJMEDIA_VID_DEV_CAP_OUTPUT_HIDE |
                     PJMEDIA_VID_DEV_CAP_OUTPUT_RESIZE |
                     PJMEDIA_VID_DEV_CAP_OUTPUT_POSITION |
                     PJMEDIA_VID_DEV_CAP_OUTPUT_WINDOW |
                     PJMEDIA_VID_DEV_CAP_OUTPUT_WINDOW_FLAGS;
        info->fmt_cnt = 1;
        pjmedia_format_init_video(&info->fmt[0], PJMEDIA_FORMAT_I420,
                                  VOXA_DEFAULT_VIDEO_WIDTH,
                                  VOXA_DEFAULT_VIDEO_HEIGHT,
                                  VOXA_DEFAULT_VIDEO_FPS, 1);
    }
    return PJ_SUCCESS;
}

static pj_status_t voxa_factory_destroy(pjmedia_vid_dev_factory *f) {
    voxa_vid_factory *vf = (voxa_vid_factory *)f;

    pj_pool_safe_release(&vf->pool);
    return PJ_SUCCESS;
}

static unsigned voxa_factory_get_dev_count(pjmedia_vid_dev_factory *f) {
    PJ_UNUSED_ARG(f);
    return VOXA_VIDEO_DEV_COUNT;
}

static pj_status_t voxa_factory_get_dev_info(pjmedia_vid_dev_factory *f,
                                             unsigned index,
                                             pjmedia_vid_dev_info *info) {
    voxa_vid_factory *vf = (voxa_vid_factory *)f;

    PJ_ASSERT_RETURN(index < VOXA_VIDEO_DEV_COUNT, PJMEDIA_EVID_INVDEV);
    pj_memcpy(info, &vf->dev_info[index], sizeof(*info));
    return PJ_SUCCESS;
}

static pj_status_t voxa_factory_default_param(pj_pool_t *pool,
                                              pjmedia_vid_dev_factory *f,
                                              unsigned index,
                                              pjmedia_vid_dev_param *param) {
    voxa_vid_factory *vf = (voxa_vid_factory *)f;

    PJ_ASSERT_RETURN(index < VOXA_VIDEO_DEV_COUNT, PJMEDIA_EVID_INVDEV);
    PJ_UNUSED_ARG(pool);

    pj_bzero(param, sizeof(*param));
    param->dir = PJMEDIA_DIR_RENDER;
    param->cap_id = PJMEDIA_VID_INVALID_DEV;
    param->rend_id = (pjmedia_vid_dev_index)index;
    param->flags = PJMEDIA_VID_DEV_CAP_FORMAT;
    param->clock_rate = VOXA_DEFAULT_VIDEO_CLOCK;
    pj_memcpy(&param->fmt, &vf->dev_info[index].fmt[0], sizeof(param->fmt));
    param->disp_size = param->fmt.det.vid.size;
    return PJ_SUCCESS;
}

static pj_status_t voxa_factory_create_stream(
    pjmedia_vid_dev_factory *f,
    pjmedia_vid_dev_param *param,
    const pjmedia_vid_dev_cb *cb,
    void *user_data,
    pjmedia_vid_dev_stream **p_vid_strm) {
    voxa_vid_factory *vf = (voxa_vid_factory *)f;
    voxa_vid_stream *strm;
    pj_pool_t *pool;
    const pjmedia_video_format_detail *vfd;

    PJ_ASSERT_RETURN(f != NULL && param != NULL && p_vid_strm != NULL,
                     PJ_EINVAL);
    PJ_UNUSED_ARG(cb);
    PJ_UNUSED_ARG(user_data);

    if (param->dir != PJMEDIA_DIR_RENDER ||
        param->rend_id < 0 ||
        param->rend_id >= VOXA_VIDEO_DEV_COUNT) {
        return PJMEDIA_EVID_INVDEV;
    }
    if (!valid_i420_format(&param->fmt)) {
        return PJMEDIA_EVID_BADFORMAT;
    }

    pool = pj_pool_create(vf->pf, "voxa-vid-stream", 512, 512, NULL);
    if (pool == NULL) {
        return PJ_ENOMEM;
    }
    strm = PJ_POOL_ZALLOC_T(pool, voxa_vid_stream);
    strm->pool = pool;
    pj_memcpy(&strm->param, param, sizeof(*param));
    strm->slot_kind = param->rend_id == VOXA_REMOTE_DEV_INDEX
                          ? VOXA_SLOT_REMOTE
                          : VOXA_SLOT_LOCAL;
    vfd = &param->fmt.det.vid;
    if (param->clock_rate != 0) {
        strm->ts_inc = PJMEDIA_SPF2(param->clock_rate, &vfd->fps, 1);
    } else {
        strm->ts_inc = PJMEDIA_SPF2(VOXA_DEFAULT_VIDEO_CLOCK, &vfd->fps, 1);
    }
    if (strm->ts_inc == 0) {
        strm->ts_inc = 1;
    }
    strm->base.op = &voxa_stream_op;
    *p_vid_strm = &strm->base;
    return PJ_SUCCESS;
}

static pj_status_t voxa_factory_refresh(pjmedia_vid_dev_factory *f) {
    PJ_UNUSED_ARG(f);
    return PJ_SUCCESS;
}

static pj_status_t voxa_stream_get_param(pjmedia_vid_dev_stream *strm,
                                         pjmedia_vid_dev_param *param) {
    voxa_vid_stream *vs = (voxa_vid_stream *)strm;

    PJ_ASSERT_RETURN(strm != NULL && param != NULL, PJ_EINVAL);
    pj_memcpy(param, &vs->param, sizeof(*param));
    return PJ_SUCCESS;
}

static pj_status_t voxa_stream_get_cap(pjmedia_vid_dev_stream *strm,
                                       pjmedia_vid_dev_cap cap,
                                       void *value) {
    voxa_vid_stream *vs = (voxa_vid_stream *)strm;

    PJ_ASSERT_RETURN(strm != NULL && value != NULL, PJ_EINVAL);

    switch (cap) {
    case PJMEDIA_VID_DEV_CAP_FORMAT:
        pj_memcpy(value, &vs->param.fmt, sizeof(vs->param.fmt));
        return PJ_SUCCESS;
    case PJMEDIA_VID_DEV_CAP_OUTPUT_HIDE:
        *(pj_bool_t *)value = vs->param.window_hide;
        return PJ_SUCCESS;
    case PJMEDIA_VID_DEV_CAP_OUTPUT_RESIZE:
        pj_memcpy(value, &vs->param.disp_size, sizeof(vs->param.disp_size));
        return PJ_SUCCESS;
    case PJMEDIA_VID_DEV_CAP_OUTPUT_POSITION:
        pj_memcpy(value, &vs->param.window_pos, sizeof(vs->param.window_pos));
        return PJ_SUCCESS;
    case PJMEDIA_VID_DEV_CAP_OUTPUT_WINDOW:
        pj_memcpy(value, &vs->param.window, sizeof(vs->param.window));
        return PJ_SUCCESS;
    case PJMEDIA_VID_DEV_CAP_OUTPUT_WINDOW_FLAGS:
        *(unsigned *)value = vs->param.window_flags;
        return PJ_SUCCESS;
    default:
        return PJMEDIA_EVID_INVCAP;
    }
}

static pj_status_t voxa_stream_set_cap(pjmedia_vid_dev_stream *strm,
                                       pjmedia_vid_dev_cap cap,
                                       const void *value) {
    voxa_vid_stream *vs = (voxa_vid_stream *)strm;

    PJ_ASSERT_RETURN(strm != NULL && value != NULL, PJ_EINVAL);

    switch (cap) {
    case PJMEDIA_VID_DEV_CAP_FORMAT:
        if (!valid_i420_format((const pjmedia_format *)value)) {
            return PJMEDIA_EVID_BADFORMAT;
        }
        pj_memcpy(&vs->param.fmt, value, sizeof(vs->param.fmt));
        vs->param.flags |= PJMEDIA_VID_DEV_CAP_FORMAT;
        return PJ_SUCCESS;
    case PJMEDIA_VID_DEV_CAP_OUTPUT_HIDE:
        vs->param.window_hide = *(const pj_bool_t *)value;
        vs->param.flags |= PJMEDIA_VID_DEV_CAP_OUTPUT_HIDE;
        return PJ_SUCCESS;
    case PJMEDIA_VID_DEV_CAP_OUTPUT_RESIZE:
        pj_memcpy(&vs->param.disp_size, value, sizeof(vs->param.disp_size));
        vs->param.flags |= PJMEDIA_VID_DEV_CAP_OUTPUT_RESIZE;
        return PJ_SUCCESS;
    case PJMEDIA_VID_DEV_CAP_OUTPUT_POSITION:
        pj_memcpy(&vs->param.window_pos, value, sizeof(vs->param.window_pos));
        vs->param.flags |= PJMEDIA_VID_DEV_CAP_OUTPUT_POSITION;
        return PJ_SUCCESS;
    case PJMEDIA_VID_DEV_CAP_OUTPUT_WINDOW:
        pj_memcpy(&vs->param.window, value, sizeof(vs->param.window));
        vs->param.flags |= PJMEDIA_VID_DEV_CAP_OUTPUT_WINDOW;
        return PJ_SUCCESS;
    case PJMEDIA_VID_DEV_CAP_OUTPUT_WINDOW_FLAGS:
        vs->param.window_flags = *(const unsigned *)value;
        vs->param.flags |= PJMEDIA_VID_DEV_CAP_OUTPUT_WINDOW_FLAGS;
        return PJ_SUCCESS;
    default:
        return PJMEDIA_EVID_INVCAP;
    }
}

static pj_status_t voxa_stream_start(pjmedia_vid_dev_stream *strm) {
    PJ_ASSERT_RETURN(strm != NULL, PJ_EINVAL);
    strm->sys.is_running = PJ_TRUE;
    return PJ_SUCCESS;
}

static pj_status_t voxa_stream_get_frame(pjmedia_vid_dev_stream *strm,
                                         pjmedia_frame *frame) {
    PJ_ASSERT_RETURN(strm != NULL && frame != NULL, PJ_EINVAL);
    frame->type = PJMEDIA_FRAME_TYPE_NONE;
    frame->size = 0;
    return PJ_SUCCESS;
}

static pj_status_t voxa_stream_put_frame(pjmedia_vid_dev_stream *strm,
                                         const pjmedia_frame *frame) {
    voxa_vid_stream *vs = (voxa_vid_stream *)strm;
    const pjmedia_video_format_info *vfi;
    const pjmedia_video_format_detail *vfd;
    pjmedia_video_apply_fmt_param vafp;
    VoxaShim *shim;

    PJ_ASSERT_RETURN(strm != NULL, PJ_EINVAL);
    if (!strm->sys.is_running || frame == NULL || frame->buf == NULL ||
        frame->size == 0) {
        return PJ_SUCCESS;
    }
    if (vs->param.fmt.id != PJMEDIA_FORMAT_I420 ||
        vs->param.fmt.type != PJMEDIA_TYPE_VIDEO ||
        vs->param.fmt.detail_type != PJMEDIA_FORMAT_DETAIL_VIDEO) {
        return PJ_SUCCESS;
    }
    vfd = &vs->param.fmt.det.vid;
    vfi = pjmedia_get_video_format_info(NULL, vs->param.fmt.id);
    if (vfi == NULL || vfi->apply_fmt == NULL || vfi->plane_cnt < 3) {
        return PJ_SUCCESS;
    }
    pj_bzero(&vafp, sizeof(vafp));
    vafp.size = vfd->size;
    vafp.buffer = (pj_uint8_t *)frame->buf;
    if (vfi->apply_fmt(vfi, &vafp) != PJ_SUCCESS ||
        frame->size < vafp.framebytes ||
        vafp.planes[0] == NULL || vafp.planes[1] == NULL ||
        vafp.planes[2] == NULL) {
        return PJ_SUCCESS;
    }

    shim = g_shim;
    if (shim == NULL || shim->on_frame == NULL) {
        return PJ_SUCCESS;
    }
    shim->on_frame(shim->user_data, vs->slot_kind,
                   vfd->size.w, vfd->size.h,
                   vafp.planes[0], vafp.planes[1], vafp.planes[2],
                   (size_t)vafp.strides[0], (size_t)vafp.strides[1],
                   (size_t)vafp.strides[2]);
    vs->ts.u64 += vs->ts_inc;
    return PJ_SUCCESS;
}

static pj_status_t voxa_stream_stop(pjmedia_vid_dev_stream *strm) {
    PJ_ASSERT_RETURN(strm != NULL, PJ_EINVAL);
    strm->sys.is_running = PJ_FALSE;
    return PJ_SUCCESS;
}

static pj_status_t voxa_stream_destroy(pjmedia_vid_dev_stream *strm) {
    voxa_vid_stream *vs = (voxa_vid_stream *)strm;

    PJ_ASSERT_RETURN(strm != NULL, PJ_EINVAL);
    pj_pool_release(vs->pool);
    return PJ_SUCCESS;
}

/* === PJSUA callbacks === */

static int effective_call_has_video(const VoxaShim *shim,
                                    const pjsua_call_info *ci) {
    unsigned i;

    if (shim == NULL || ci == NULL || !shim->video_enabled) {
        return 0;
    }
    if (ci->media_cnt > 0) {
        for (i = 0; i < ci->media_cnt; ++i) {
            const pjsua_call_media_info *med = &ci->media[i];
            if (med->type == PJMEDIA_TYPE_VIDEO &&
                med->status != PJSUA_CALL_MEDIA_NONE &&
                med->status != PJSUA_CALL_MEDIA_ERROR &&
                med->dir != PJMEDIA_DIR_NONE) {
                return 1;
            }
        }
        return 0;
    }
    return ci->setting.vid_cnt > 0 ? 1 : 0;
}

static void stop_local_preview(VoxaShim *shim) {
    if (shim == NULL || shim->cap_dev_id == PJMEDIA_VID_INVALID_DEV) {
        return;
    }
    pjsua_vid_preview_stop(shim->cap_dev_id);
}

static void trim_bounds(const char *ptr, size_t len, const char **out_start,
                        size_t *out_len) {
    while (len > 0 && (ptr[0] == ' ' || ptr[0] == '\t')) {
        ptr++;
        len--;
    }
    while (len > 0 && (ptr[len - 1] == ' ' || ptr[len - 1] == '\t')) {
        len--;
    }
    *out_start = ptr;
    *out_len = len;
}

static int extract_display_prefix(const pj_str_t *src, char *dst, size_t cap) {
    const char *lt;
    const char *gt;
    const char *p;
    size_t len;
    size_t plen;

    if (dst == NULL || cap == 0) {
        return 0;
    }
    dst[0] = '\0';
    if (src == NULL || src->ptr == NULL || src->slen <= 0) {
        return 0;
    }
    len = (size_t)src->slen;
    lt = (const char *)memchr(src->ptr, '<', len);
    if (lt == NULL) {
        return 0;
    }
    gt = (const char *)memchr(lt + 1, '>', len - (size_t)((lt + 1) - src->ptr));
    if (gt == NULL) {
        return 0;
    }

    trim_bounds(src->ptr, (size_t)(lt - src->ptr), &p, &plen);
    if (plen == 0) {
        return 0;
    }
    if (plen >= 2 && p[0] == '"' && p[plen - 1] == '"') {
        const char *inner;
        size_t inner_len;
        trim_bounds(p + 1, plen - 2, &inner, &inner_len);
        if (inner_len == 0) {
            return 0;
        }
    }

    if (plen >= cap) {
        plen = cap - 1;
    }
    memcpy(dst, p, plen);
    dst[plen] = '\0';
    return 1;
}

static int extract_angle_uri(const pj_str_t *src, char *dst, size_t cap) {
    const char *p;
    const char *lt;
    size_t len;
    size_t ulen;

    if (dst == NULL || cap == 0) {
        return 0;
    }
    dst[0] = '\0';
    if (src == NULL || src->ptr == NULL || src->slen <= 0) {
        return 0;
    }
    len = (size_t)src->slen;
    lt = (const char *)memchr(src->ptr, '<', len);
    if (lt != NULL) {
        const char *gt =
            (const char *)memchr(lt + 1, '>', len - (size_t)((lt + 1) - src->ptr));
        if (gt != NULL) {
            trim_bounds(lt + 1, (size_t)(gt - (lt + 1)), &p, &ulen);
        } else {
            trim_bounds(src->ptr, len, &p, &ulen);
        }
    } else {
        trim_bounds(src->ptr, len, &p, &ulen);
    }

    if (ulen == 0) {
        return 0;
    }
    if (ulen >= cap) {
        ulen = cap - 1;
    }
    memcpy(dst, p, ulen);
    dst[ulen] = '\0';
    return 1;
}

static pj_str_t resolve_call_peer(const VoxaShim *shim,
                                  const pjsua_call_info *ci,
                                  char *out, size_t cap) {
    char uri_buf[320];
    char prefix_buf[256];
    const pj_str_t *uri_src;
    int has_uri;
    int has_name;

    if (out == NULL || cap == 0) {
        return pj_str("");
    }
    out[0] = '\0';
    if (shim == NULL || ci == NULL) {
        return pj_str(out);
    }

    if (shim->is_registrar) {
        uri_src = &ci->remote_info;
        has_name = extract_display_prefix(&ci->remote_info, prefix_buf,
                                          sizeof(prefix_buf)) ||
                   extract_display_prefix(&ci->remote_contact, prefix_buf,
                                          sizeof(prefix_buf));
    } else {
        uri_src = ci->remote_contact.slen > 0 ? &ci->remote_contact
                                              : &ci->remote_info;
        has_name = extract_display_prefix(&ci->remote_contact, prefix_buf,
                                          sizeof(prefix_buf)) ||
                   extract_display_prefix(&ci->remote_info, prefix_buf,
                                          sizeof(prefix_buf));
    }

    if (!has_name && shim->remote_pai_name[0] != '\0') {
        copy_string(prefix_buf, sizeof(prefix_buf), shim->remote_pai_name);
        has_name = 1;
    }

    has_uri = extract_angle_uri(uri_src, uri_buf, sizeof(uri_buf));
    if (!has_uri && uri_src != &ci->remote_info) {
        has_uri = extract_angle_uri(&ci->remote_info, uri_buf, sizeof(uri_buf));
    }

    if (has_uri && has_name) {
        snprintf(out, cap, "%s <%s>", prefix_buf, uri_buf);
        out[cap - 1] = '\0';
    } else if (has_uri) {
        copy_string(out, cap, uri_buf);
    }
    return pj_str(out);
}

static int has_transport_param(const char *uri) {
    const char *needle = ";transport=";
    size_t needle_len = strlen(needle);
    const char *p;

    if (uri == NULL) {
        return 0;
    }
    for (p = uri; *p != '\0'; ++p) {
        if (pj_ansi_strnicmp(p, needle, needle_len) == 0) {
            return 1;
        }
    }
    return 0;
}

static const char *apply_default_transport(const VoxaShim *shim,
                                           const char *target_uri,
                                           char *buf, size_t cap) {
    int written;

    if (shim == NULL || target_uri == NULL || buf == NULL || cap == 0) {
        return target_uri;
    }
    if (shim->transport_mode != VOXA_TRANSPORT_TCP ||
        has_transport_param(target_uri)) {
        return target_uri;
    }
    written = snprintf(buf, cap, "%s;transport=tcp", target_uri);
    if (written < 0 || (size_t)written >= cap) {
        return target_uri;
    }
    return buf;
}

static int extract_pai_display_name(const pjsip_msg *msg,
                                    char *dst, size_t cap) {
    static const char *const header_names[] = {
        "P-Asserted-Identity",
        "Remote-Party-ID",
    };
    size_t i;

    if (dst == NULL || cap == 0) {
        return 0;
    }
    dst[0] = '\0';
    if (msg == NULL) {
        return 0;
    }
    for (i = 0; i < sizeof(header_names) / sizeof(header_names[0]); ++i) {
        pj_str_t hname = pj_str((char *)header_names[i]);
        const pjsip_hdr *hdr =
            (const pjsip_hdr *)pjsip_msg_find_hdr_by_name(msg, &hname, NULL);

        if (hdr != NULL && hdr->type == PJSIP_H_OTHER) {
            const pjsip_generic_string_hdr *ghdr =
                (const pjsip_generic_string_hdr *)hdr;
            if (extract_display_prefix(&ghdr->hvalue, dst, cap)) {
                return 1;
            }
        }
    }
    return 0;
}

static int update_remote_pai_from_msg(VoxaShim *shim, const pjsip_msg *msg) {
    char parsed[256];

    if (shim == NULL || msg == NULL) {
        return 0;
    }
    if (!extract_pai_display_name(msg, parsed, sizeof(parsed))) {
        return 0;
    }
    if (strcmp(shim->remote_pai_name, parsed) == 0) {
        return 0;
    }
    copy_string(shim->remote_pai_name, sizeof(shim->remote_pai_name), parsed);
    return 1;
}

static int update_remote_pai_from_event(VoxaShim *shim, pjsip_event *e) {
    const pjsip_msg *msg = NULL;

    if (shim == NULL || e == NULL) {
        return 0;
    }
    if (e->type == PJSIP_EVENT_TSX_STATE &&
        e->body.tsx_state.type == PJSIP_EVENT_RX_MSG &&
        e->body.tsx_state.src.rdata != NULL) {
        msg = e->body.tsx_state.src.rdata->msg_info.msg;
    } else if (e->type == PJSIP_EVENT_RX_MSG &&
               e->body.rx_msg.rdata != NULL) {
        msg = e->body.rx_msg.rdata->msg_info.msg;
    }
    return update_remote_pai_from_msg(shim, msg);
}

static void emit_call_idle(VoxaShim *shim) {
    pj_str_t empty = { NULL, 0 };

    emit_event_pjstr(shim, VOXA_EV_CALL_STATE, VOXA_CALL_IDLE, 0, 0,
                     &empty, &empty);
}

static void voxa_on_call_sdp_created(pjsua_call_id call_id,
                                     pjmedia_sdp_session *sdp,
                                     pj_pool_t *pool,
                                     const pjmedia_sdp_session *rem_sdp) {
    unsigned i;

    PJ_UNUSED_ARG(call_id);
    PJ_UNUSED_ARG(pool);
    PJ_UNUSED_ARG(rem_sdp);
    if (sdp == NULL) {
        return;
    }

    /* Trim redundant SDP fields to keep UDP INVITEs below PJSIP's 1300 B TCP threshold. */
    sdp->name = pj_str("-");
    pjmedia_sdp_attr_remove_all(&sdp->attr_count, sdp->attr, "X-nat");
    sdp->bandw_count = 0;

    for (i = 0; i < sdp->media_count; ++i) {
        pjmedia_sdp_media *m = sdp->media[i];

        pjmedia_sdp_attr_remove_all(&m->attr_count, m->attr, "ssrc");
        pjmedia_sdp_attr_remove_all(&m->attr_count, m->attr, "sendrecv");
        if (pj_stricmp2(&m->desc.media, "audio") == 0) {
            m->bandw_count = 0;
        }
        if (g_shim == NULL || !g_shim->ice_enabled) {
            pjmedia_sdp_attr_remove_all(&m->attr_count, m->attr, "rtcp");
        }
    }

    if (sdp->conn == NULL && sdp->media_count > 1 && sdp->media[0]->conn != NULL) {
        const pjmedia_sdp_conn *first = sdp->media[0]->conn;
        int same = 1;

        for (i = 1; i < sdp->media_count; ++i) {
            const pjmedia_sdp_conn *c = sdp->media[i]->conn;

            if (c == NULL ||
                pj_strcmp(&c->net_type, &first->net_type) != 0 ||
                pj_strcmp(&c->addr_type, &first->addr_type) != 0 ||
                pj_strcmp(&c->addr, &first->addr) != 0) {
                same = 0;
                break;
            }
        }
        if (same) {
            sdp->conn = sdp->media[0]->conn;
            for (i = 0; i < sdp->media_count; ++i) {
                sdp->media[i]->conn = NULL;
            }
        }
    }
}

static void emit_call_state_once(VoxaShim *shim, const pjsua_call_info *ci,
                                 int phase) {
    char peer_buf[512];
    pj_str_t peer;
    int has_video;
    int outgoing;

    if (shim == NULL || ci == NULL) {
        return;
    }
    has_video = effective_call_has_video(shim, ci);
    if (phase == VOXA_CALL_CONFIRMED && !has_video) {
        stop_local_preview(shim);
        shim->camera_enabled = 0;
    }
    peer = resolve_call_peer(shim, ci, peer_buf, sizeof(peer_buf));
    if (shim->last_state_call_id == ci->id &&
        shim->last_state_phase == phase &&
        shim->last_state_has_video == has_video &&
        strcmp(shim->last_state_peer, peer_buf) == 0) {
        return;
    }
    shim->last_state_call_id = ci->id;
    shim->last_state_phase = phase;
    shim->last_state_has_video = has_video;
    copy_string(shim->last_state_peer, sizeof(shim->last_state_peer), peer_buf);

    outgoing = ci->role == PJSIP_ROLE_UAC ? 1 : 0;
    emit_event_pjstr(shim, VOXA_EV_CALL_STATE, phase, has_video, outgoing,
                     &peer, &ci->state_text);
}

static pj_status_t ensure_local_preview(VoxaShim *shim) {
    pjsua_vid_preview_param prm;

    if (shim == NULL || shim->cap_dev_id == PJMEDIA_VID_INVALID_DEV ||
        shim->local_rend_id == PJMEDIA_VID_INVALID_DEV) {
        return PJMEDIA_EVID_INVDEV;
    }
    pjsua_vid_preview_param_default(&prm);
    prm.rend_id = shim->local_rend_id;
    prm.show = PJ_TRUE;
    return pjsua_vid_preview_start(shim->cap_dev_id, &prm);
}

static void apply_mic_muted(VoxaShim *shim, pjsua_conf_port_id conf_slot) {
    float level;

    if (shim == NULL || conf_slot == PJSUA_INVALID_ID) {
        return;
    }
    level = shim->mic_muted ? 0.0f : 1.0f;
    pjsua_conf_adjust_tx_level(conf_slot, level);
    pjsua_conf_adjust_rx_level(0, level);
}

static void voxa_on_call_state(pjsua_call_id call_id, pjsip_event *e) {
    VoxaShim *shim = g_shim;
    pjsua_call_info ci;
    int phase;

    PJ_UNUSED_ARG(e);
    if (shim == NULL) {
        return;
    }
    if (pjsua_call_get_info(call_id, &ci) != PJ_SUCCESS) {
        return;
    }

    if (ci.state == PJSIP_INV_STATE_DISCONNECTED) {
        if (call_id == shim->active_call_id) {
            char peer_buf[512];
            pj_str_t peer;

            stop_local_preview(shim);
            pjsua_conf_adjust_rx_level(0, 1.0f);
            shim->mic_muted = 0;
            shim->camera_enabled = 1;
            shim->active_call_id = PJSUA_INVALID_ID;
            shim->last_state_call_id = PJSUA_INVALID_ID;
            shim->last_state_phase = -1;
            shim->last_state_has_video = -1;
            shim->last_state_peer[0] = '\0';
            shim->remote_pai_name[0] = '\0';
            peer = resolve_call_peer(shim, &ci, peer_buf, sizeof(peer_buf));
            emit_event_pjstr(shim, VOXA_EV_CALL_ENDED,
                             (int)ci.last_status, 0, 0,
                             &peer, &ci.last_status_text);
        }
        return;
    }

    if (call_id != shim->active_call_id) {
        return;
    }
    update_remote_pai_from_event(shim, e);
    switch (ci.state) {
    case PJSIP_INV_STATE_CALLING:
        phase = VOXA_CALL_DIALING;
        break;
    case PJSIP_INV_STATE_EARLY:
    case PJSIP_INV_STATE_INCOMING:
        phase = VOXA_CALL_RINGING;
        break;
    case PJSIP_INV_STATE_CONFIRMED:
        phase = VOXA_CALL_CONFIRMED;
        break;
    default:
        return;
    }
    emit_call_state_once(shim, &ci, phase);
}

static void voxa_on_call_tsx_state(pjsua_call_id call_id,
                                   pjsip_transaction *tsx,
                                   pjsip_event *e) {
    VoxaShim *shim = g_shim;
    pjsua_call_info ci;
    int phase;

    PJ_UNUSED_ARG(tsx);
    if (shim == NULL || call_id != shim->active_call_id) {
        return;
    }
    if (!update_remote_pai_from_event(shim, e)) {
        return;
    }
    if (pjsua_call_get_info(call_id, &ci) != PJ_SUCCESS) {
        return;
    }
    switch (ci.state) {
    case PJSIP_INV_STATE_EARLY:
    case PJSIP_INV_STATE_INCOMING:
        phase = VOXA_CALL_RINGING;
        break;
    case PJSIP_INV_STATE_CONFIRMED:
        phase = VOXA_CALL_CONFIRMED;
        break;
    default:
        return;
    }
    emit_call_state_once(shim, &ci, phase);
}

static void voxa_on_incoming_call(pjsua_acc_id acc_id, pjsua_call_id call_id,
                                  pjsip_rx_data *rdata) {
    VoxaShim *shim = g_shim;
    pjsua_call_info ci;
    char peer_buf[512];
    pj_str_t peer;
    int has_video;

    PJ_UNUSED_ARG(acc_id);
    if (shim == NULL) {
        return;
    }
    if (pjsua_call_get_info(call_id, &ci) != PJ_SUCCESS) {
        return;
    }

    peer = resolve_call_peer(shim, &ci, peer_buf, sizeof(peer_buf));
    if (shim->active_call_id != PJSUA_INVALID_ID &&
        shim->active_call_id != call_id) {
        pjsua_call_answer(call_id, 486, NULL, NULL);
        emit_event_pjstr(shim, VOXA_EV_BUSY_REJECTED, 486, 0, 0,
                         &peer, &ci.last_status_text);
        return;
    }

    shim->active_call_id = call_id;
    shim->mic_muted = 0;
    shim->camera_enabled = 1;
    shim->remote_pai_name[0] = '\0';
    if (rdata != NULL) {
        update_remote_pai_from_msg(shim, rdata->msg_info.msg);
    }
    peer = resolve_call_peer(shim, &ci, peer_buf, sizeof(peer_buf));
    has_video = (ci.rem_vid_cnt > 0 && shim->video_enabled) ? 1 : 0;

    shim->last_state_call_id = call_id;
    shim->last_state_phase = VOXA_CALL_RINGING;
    shim->last_state_has_video = has_video;
    copy_string(shim->last_state_peer, sizeof(shim->last_state_peer), peer_buf);

    pjsua_call_answer(call_id, 180, NULL, NULL);
    emit_event_pjstr(shim, VOXA_EV_INCOMING_CALL, 180,
                     has_video, ci.role == PJSIP_ROLE_UAC ? 1 : 0,
                     &peer, &ci.state_text);
}

static void voxa_on_call_media_state(pjsua_call_id call_id) {
    VoxaShim *shim = g_shim;
    pjsua_call_info ci;
    unsigned i;

    if (shim == NULL || call_id != shim->active_call_id) {
        return;
    }
    if (pjsua_call_get_info(call_id, &ci) != PJ_SUCCESS) {
        return;
    }

    for (i = 0; i < ci.media_cnt; ++i) {
        const pjsua_call_media_info *med = &ci.media[i];

        if (med->status != PJSUA_CALL_MEDIA_ACTIVE) {
            continue;
        }
        if (med->type == PJMEDIA_TYPE_AUDIO) {
            pjsua_conf_port_id slot = med->stream.aud.conf_slot;

            if (slot == PJSUA_INVALID_ID) {
                continue;
            }
            pjsua_conf_connect(slot, 0);
            pjsua_conf_connect(0, slot);
            apply_mic_muted(shim, slot);
        } else if (med->type == PJMEDIA_TYPE_VIDEO) {
            pjsua_vid_win_id win_id = med->stream.vid.win_in;

            if (win_id != PJSUA_INVALID_ID) {
                pjsua_vid_win_info wi;
                if (pjsua_vid_win_get_info(win_id, &wi) == PJ_SUCCESS &&
                    wi.rdr_dev != shim->remote_rend_id) {
                    PJ_LOG(2, ("voxa-pjsip",
                               "Remote video window %d uses render device %d, "
                               "expected %d",
                               win_id, wi.rdr_dev, shim->remote_rend_id));
                }
            }

            if (shim->video_enabled && shim->camera_enabled) {
                if (ensure_local_preview(shim) != PJ_SUCCESS) {
                    PJ_LOG(2, ("voxa-pjsip",
                               "Unable to start local preview for call %d",
                               call_id));
                }
                if (!pjsua_call_vid_stream_is_running(call_id, -1,
                                                       PJMEDIA_DIR_ENCODING)) {
                    pj_status_t status = pjsua_call_set_vid_strm(
                        call_id, PJSUA_CALL_VID_STRM_START_TRANSMIT, NULL);
                    if (status != PJ_SUCCESS) {
                        PJ_LOG(2, ("voxa-pjsip",
                                   "Unable to start video transmit for call %d "
                                   "(status=%d)", call_id, status));
                    }
                }
            } else if (pjsua_call_vid_stream_is_running(call_id, -1,
                                                         PJMEDIA_DIR_ENCODING)) {
                pjsua_call_set_vid_strm(
                    call_id, PJSUA_CALL_VID_STRM_STOP_TRANSMIT, NULL);
            }
        }
    }

    if (ci.state == PJSIP_INV_STATE_CONFIRMED) {
        if (!effective_call_has_video(shim, &ci)) {
            stop_local_preview(shim);
            shim->camera_enabled = 0;
        }
        emit_call_state_once(shim, &ci, VOXA_CALL_CONFIRMED);
    }
}

static void voxa_on_reg_state2(pjsua_acc_id acc_id, pjsua_reg_info *info) {
    VoxaShim *shim = g_shim;
    pjsua_acc_info ai;
    char err_msg[PJ_ERR_MSG_SIZE];
    int reg_state;
    int code;
    int renew = 1;
    pj_status_t status = PJ_SUCCESS;
    pj_str_t reason = { NULL, 0 };
    pj_str_t empty = { NULL, 0 };

    if (shim == NULL || acc_id != shim->acc_id) {
        return;
    }

    if (info != NULL && info->cbparam != NULL) {
        code = info->cbparam->code;
        status = info->cbparam->status;
        reason = info->cbparam->reason;
        renew = info->renew ? 1 : 0;
        if (status != PJ_SUCCESS) {
            reason = pj_strerror(status, err_msg, sizeof(err_msg));
        }
    } else if (pjsua_acc_get_info(acc_id, &ai) == PJ_SUCCESS) {
        code = (int)ai.status;
        reason = ai.status_text;
    } else {
        return;
    }

    if (status != PJ_SUCCESS) {
        reg_state = VOXA_REG_FAILED;
    } else if (code >= 200 && code < 300) {
        reg_state = renew ? VOXA_REG_REGISTERED : VOXA_REG_DISABLED;
    } else if (code == 0 || code == PJSIP_SC_TRYING) {
        reg_state = VOXA_REG_REGISTERING;
    } else {
        reg_state = VOXA_REG_FAILED;
    }
    emit_event_pjstr(shim, VOXA_EV_REG_STATE, reg_state, code, 0,
                     &empty, &reason);
}

static void voxa_on_pager(pjsua_call_id call_id, const pj_str_t *from,
                          const pj_str_t *to, const pj_str_t *contact,
                          const pj_str_t *mime_type, const pj_str_t *body) {
    VoxaShim *shim = g_shim;

    PJ_UNUSED_ARG(call_id);
    PJ_UNUSED_ARG(to);
    PJ_UNUSED_ARG(contact);
    PJ_UNUSED_ARG(mime_type);
    if (shim == NULL) {
        return;
    }
    emit_event_pjstr(shim, VOXA_EV_MESSAGE_RECEIVED, 0, 0, 0, from, body);
}

static void voxa_on_pager_status(pjsua_call_id call_id, const pj_str_t *to,
                                 const pj_str_t *body, void *user_data,
                                 pjsip_status_code status,
                                 const pj_str_t *reason) {
    VoxaShim *shim = g_shim;
    int ok;

    PJ_UNUSED_ARG(call_id);
    PJ_UNUSED_ARG(body);
    PJ_UNUSED_ARG(user_data);
    if (shim == NULL) {
        return;
    }
    ok = (status >= 200 && status < 300) ? 1 : 0;
    emit_event_pjstr(shim, VOXA_EV_MESSAGE_STATUS, (int)status, ok, 0,
                     to, reason);
}

/* === Initialization and public shim API === */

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
    pjsua_config ua_cfg;
    pjsua_logging_config log_cfg;
    pjsua_media_config media_cfg;
    pjsua_transport_config tp_cfg;
    pjsua_transport_info tp_info;
    pjsua_acc_config acc_cfg;
    pjsua_acc_id acc_id = PJSUA_INVALID_ID;
    pjsua_transport_id transport_id = PJSUA_INVALID_ID;
    pj_status_t status;
    pj_ssize_t i;
    VoxaShim *shim = NULL;
    unsigned actual_port = 0;
    char local_uri[512];
    char domain_part[256];
    char acc_id_uri[640];
    char reg_uri[280];
    const char *domain;
    const char *username;
    const char *password;

    if (out_shim != NULL) {
        *out_shim = NULL;
    }
    copy_string(out_local_uri, local_uri_cap, "");
    if (err_buf != NULL && err_cap > 0) {
        err_buf[0] = '\0';
    }
    if (cfg == NULL || out_shim == NULL) {
        set_error(err_buf, err_cap, "invalid arguments to voxa_shim_init");
        return -1;
    }

    shim = (VoxaShim *)calloc(1, sizeof(*shim));
    if (shim == NULL) {
        set_error(err_buf, err_cap, "out of memory allocating VoxaShim");
        return -1;
    }
    shim->on_event = on_event;
    shim->on_frame = on_frame;
    shim->user_data = user_data;
    shim->transport_id = PJSUA_INVALID_ID;
    shim->tcp_transport_id = PJSUA_INVALID_ID;
    shim->acc_id = PJSUA_INVALID_ID;
    shim->active_call_id = PJSUA_INVALID_ID;
    shim->local_rend_id = PJMEDIA_VID_INVALID_DEV;
    shim->remote_rend_id = PJMEDIA_VID_INVALID_DEV;
    shim->cap_dev_id = PJMEDIA_VID_INVALID_DEV;
    shim->mic_muted = 0;
    shim->camera_enabled = 1;
    shim->video_enabled = cfg->video_enabled ? 1 : 0;
    shim->is_registrar = cfg->is_registrar ? 1 : 0;
    shim->ice_enabled = cfg->ice_enabled ? 1 : 0;
    shim->transport_mode = cfg->transport_mode;
    copy_string(shim->display_name, sizeof(shim->display_name),
                cfg->display_name != NULL ? cfg->display_name : "");
    shim->local_uri[0] = '\0';
    shim->remote_pai_name[0] = '\0';
    shim->last_state_call_id = PJSUA_INVALID_ID;
    shim->last_state_phase = -1;
    shim->last_state_has_video = -1;
    shim->last_state_peer[0] = '\0';
    g_shim = shim;

    status = pjsua_create();
    if (status != PJ_SUCCESS) {
        set_status_error(err_buf, err_cap, "pjsua_create failed", status);
        goto on_error;
    }

    pjsua_config_default(&ua_cfg);
    pjsua_logging_config_default(&log_cfg);
    pjsua_media_config_default(&media_cfg);

    /* Drive SIP signaling exclusively from SipActor's voxa_shim_poll loop. */
    ua_cfg.thread_cnt = 0;
    ua_cfg.max_calls = VOXA_MAX_CALLS;
    ua_cfg.user_agent = pj_str("Voxa/0.1");
    ua_cfg.use_timer = PJSUA_SIP_TIMER_INACTIVE;
    ua_cfg.require_100rel = PJSUA_100REL_NOT_USED;
    ua_cfg.cb.on_reg_state2 = &voxa_on_reg_state2;
    ua_cfg.cb.on_incoming_call = &voxa_on_incoming_call;
    ua_cfg.cb.on_call_state = &voxa_on_call_state;
    ua_cfg.cb.on_call_tsx_state = &voxa_on_call_tsx_state;
    ua_cfg.cb.on_call_media_state = &voxa_on_call_media_state;
    ua_cfg.cb.on_call_sdp_created = &voxa_on_call_sdp_created;
    ua_cfg.cb.on_pager = &voxa_on_pager;
    ua_cfg.cb.on_pager_status = &voxa_on_pager_status;
    if (cfg->stun_server != NULL && cfg->stun_server[0] != '\0') {
        ua_cfg.stun_srv_cnt = 1;
        ua_cfg.stun_srv[0] = pj_str((char *)cfg->stun_server);
    }

    log_cfg.level = 3;
    log_cfg.console_level = 2;
    media_cfg.enable_ice = cfg->ice_enabled ? PJ_TRUE : PJ_FALSE;

    status = pjsua_init(&ua_cfg, &log_cfg, &media_cfg);
    if (status != PJ_SUCCESS) {
        set_status_error(err_buf, err_cap, "pjsua_init failed", status);
        goto on_error;
    }
    pjsip_cfg()->endpt.allow_port_in_fromto_hdr =
        shim->is_registrar ? PJ_FALSE : PJ_TRUE;
    pjsip_cfg()->endpt.disable_tcp_switch =
        (shim->transport_mode == VOXA_TRANSPORT_UDP) ? PJ_TRUE : PJ_FALSE;
    pjsip_cfg()->endpt.use_compact_form = PJ_TRUE;
    {
        pj_bool_t has_te = PJ_FALSE;
        pjmedia_endpt_set_flag(pjsua_get_pjmedia_endpt(),
                               PJMEDIA_ENDPT_HAS_TELEPHONE_EVENT_FLAG,
                               &has_te);
    }

    status = pjmedia_vid_register_factory(&voxa_vid_factory_create, NULL);
    if (status != PJ_SUCCESS) {
        set_status_error(err_buf, err_cap,
                         "registering custom video factory failed", status);
        goto on_error;
    }

    for (i = 0; i < (pj_ssize_t)pjsua_vid_dev_count(); ++i) {
        pjmedia_vid_dev_info info;

        if (pjsua_vid_dev_get_info((pjmedia_vid_dev_index)i, &info) !=
            PJ_SUCCESS) {
            continue;
        }
        if (pj_ansi_stricmp(info.driver, VOXA_VIDEO_DRIVER_NAME) == 0) {
            if (pj_ansi_stricmp(info.name, "Voxa Local Preview Sink") == 0) {
                shim->local_rend_id = info.id;
            } else if (pj_ansi_stricmp(info.name,
                                       "Voxa Remote Video Sink") == 0) {
                shim->remote_rend_id = info.id;
            }
        }
        if ((info.dir & PJMEDIA_DIR_CAPTURE) != 0 &&
            shim->cap_dev_id == PJMEDIA_VID_INVALID_DEV) {
            if (cfg->colorbar_video) {
                if (pj_ansi_stricmp(info.driver, "Colorbar") == 0) {
                    shim->cap_dev_id = info.id;
                }
            }
        }
    }
    if (shim->local_rend_id == PJMEDIA_VID_INVALID_DEV ||
        shim->remote_rend_id == PJMEDIA_VID_INVALID_DEV) {
        set_error(err_buf, err_cap,
                  "custom video render devices were not found");
        goto on_error;
    }

    if (shim->cap_dev_id == PJMEDIA_VID_INVALID_DEV) {
        pjmedia_vid_dev_info info;
        if (pjmedia_vid_dev_get_info(PJMEDIA_VID_DEFAULT_CAPTURE_DEV,
                                     &info) == PJ_SUCCESS &&
            (info.dir & PJMEDIA_DIR_CAPTURE) != 0) {
            shim->cap_dev_id = info.id;
        } else {
            for (i = 0; i < (pj_ssize_t)pjsua_vid_dev_count(); ++i) {
                if (pjsua_vid_dev_get_info((pjmedia_vid_dev_index)i,
                                           &info) == PJ_SUCCESS &&
                    (info.dir & PJMEDIA_DIR_CAPTURE) != 0) {
                    shim->cap_dev_id = info.id;
                    break;
                }
            }
        }
        if (shim->cap_dev_id == PJMEDIA_VID_INVALID_DEV) {
            shim->cap_dev_id = PJMEDIA_VID_DEFAULT_CAPTURE_DEV;
        }
    }

    if (cfg->null_audio) {
        status = pjsua_set_null_snd_dev();
        if (status != PJ_SUCCESS) {
            set_status_error(err_buf, err_cap,
                             "enabling null audio device failed", status);
            goto on_error;
        }
    }

    /* Codec priorities: keep only Opus/PCMU/PCMA to shrink UDP SDP; H264 before VP8 for video. */
    {
        pj_str_t opus = pj_str("opus/48000/2");
        pj_str_t pcmu = pj_str("PCMU/8000/1");
        pj_str_t pcma = pj_str("PCMA/8000/1");
        pj_str_t vp8 = pj_str("VP8");
        pj_str_t h264 = pj_str("H264");
        pjsua_codec_info aud_codecs[32];
        unsigned aud_codec_cnt = 32;
        pjsua_codec_info vid_codecs[16];
        unsigned vid_codec_cnt = 16;
        unsigned idx;

        if (pjsua_enum_codecs(aud_codecs, &aud_codec_cnt) == PJ_SUCCESS) {
            for (idx = 0; idx < aud_codec_cnt; ++idx) {
                pj_str_t *id = &aud_codecs[idx].codec_id;
                if (pj_stricmp(id, &opus) != 0 &&
                    pj_stricmp(id, &pcmu) != 0 &&
                    pj_stricmp(id, &pcma) != 0) {
                    pjsua_codec_set_priority(id, PJMEDIA_CODEC_PRIO_DISABLED);
                }
            }
        }

        pjsua_codec_set_priority(&pcmu, PJMEDIA_CODEC_PRIO_NORMAL);
        pjsua_codec_set_priority(&pcma, PJMEDIA_CODEC_PRIO_NORMAL);
        pjsua_codec_set_priority(&opus, PJMEDIA_CODEC_PRIO_HIGHEST);

        pjsua_vid_codec_set_priority(&vp8, PJMEDIA_CODEC_PRIO_HIGHEST - 1);
        pjsua_vid_codec_set_priority(&h264, PJMEDIA_CODEC_PRIO_HIGHEST);

        if (pjsua_vid_enum_codecs(vid_codecs, &vid_codec_cnt) == PJ_SUCCESS) {
            for (idx = 0; idx < vid_codec_cnt; ++idx) {
                PJ_LOG(3, ("voxa_pjsip", "video codec: %.*s (prio=%u)",
                           (int)vid_codecs[idx].codec_id.slen,
                           vid_codecs[idx].codec_id.ptr,
                           (unsigned)vid_codecs[idx].priority));
            }
        }
    }

    pjsua_transport_config_default(&tp_cfg);
    tp_cfg.port = cfg->bind_port;
    tp_cfg.bound_addr = pj_str("0.0.0.0");
    status = pjsua_transport_create(PJSIP_TRANSPORT_UDP, &tp_cfg,
                                    &transport_id);
    if (status != PJ_SUCCESS) {
        set_status_error(err_buf, err_cap, "transport bind failed", status);
        goto on_error;
    }
    shim->transport_id = transport_id;

    status = pjsua_transport_get_info(transport_id, &tp_info);
    if (status != PJ_SUCCESS) {
        set_status_error(err_buf, err_cap,
                         "querying bound transport failed", status);
        goto on_error;
    }
    actual_port = pj_sockaddr_get_port(&tp_info.local_addr);
    if (actual_port == 0) {
        actual_port = cfg->bind_port;
    }

    /* Enable TCP transport so PJSIP can auto-switch large requests (>= 1300 B). */
    {
        pjsua_transport_config tcp_cfg;
        pjsua_transport_id tcp_id = PJSUA_INVALID_ID;
        pj_status_t tcp_status;

        pjsua_transport_config_default(&tcp_cfg);
        tcp_cfg.port = actual_port;
        tcp_cfg.bound_addr = pj_str("0.0.0.0");
        tcp_status = pjsua_transport_create(PJSIP_TRANSPORT_TCP, &tcp_cfg,
                                            &tcp_id);
        if (tcp_status != PJ_SUCCESS) {
            tcp_cfg.port = 0;
            tcp_status = pjsua_transport_create(PJSIP_TRANSPORT_TCP, &tcp_cfg,
                                                &tcp_id);
        }
        if (tcp_status == PJ_SUCCESS) {
            shim->tcp_transport_id = tcp_id;
        } else if (shim->transport_mode == VOXA_TRANSPORT_TCP) {
            set_status_error(err_buf, err_cap, "creating TCP transport failed",
                             tcp_status);
            goto on_error;
        } else {
            PJ_LOG(2, ("voxa-pjsip",
                       "Unable to create TCP SIP transport (status=%d); "
                       "continuing with UDP only", tcp_status));
        }
    }

    if (cfg->is_registrar) {
        domain = cfg->domain != NULL ? cfg->domain : "";
        username = cfg->username != NULL ? cfg->username : "";
        password = cfg->password != NULL ? cfg->password : "";
        if (strncmp(domain, "sip:", 4) == 0) {
            domain += 4;
        }
        snprintf(domain_part, sizeof(domain_part), "%s", domain);
        snprintf(local_uri, sizeof(local_uri), "sip:%s@%s",
                 username, domain_part);
        format_name_addr(acc_id_uri, sizeof(acc_id_uri),
                         cfg->display_name, local_uri);

        pjsua_acc_config_default(&acc_cfg);
        acc_cfg.id = pj_str(acc_id_uri);
        if (shim->transport_mode == VOXA_TRANSPORT_TCP) {
            snprintf(reg_uri, sizeof(reg_uri), "sip:%s;transport=tcp",
                     domain_part);
        } else {
            snprintf(reg_uri, sizeof(reg_uri), "sip:%s", domain_part);
        }
        acc_cfg.reg_uri = pj_str(reg_uri);
        acc_cfg.cred_count = 1;
        acc_cfg.cred_info[0].realm = pj_str("*");
        acc_cfg.cred_info[0].scheme = pj_str("digest");
        acc_cfg.cred_info[0].username = pj_str((char *)username);
        acc_cfg.cred_info[0].data_type = PJSIP_CRED_DATA_PLAIN_PASSWD;
        acc_cfg.cred_info[0].data = pj_str((char *)password);
        acc_cfg.vid_cap_dev = shim->cap_dev_id;
        acc_cfg.vid_rend_dev = shim->remote_rend_id;
        acc_cfg.vid_in_auto_show = PJ_TRUE;
        acc_cfg.vid_out_auto_transmit = PJ_FALSE;

        status = pjsua_acc_add(&acc_cfg, PJ_TRUE, &acc_id);
        if (status != PJ_SUCCESS) {
            set_status_error(err_buf, err_cap, "creating account failed",
                             status);
            goto on_error;
        }
        shim->acc_id = acc_id;
        {
            pj_str_t empty = { NULL, 0 };
            pj_str_t registering = pj_str("registering");
            emit_event_pjstr(shim, VOXA_EV_REG_STATE,
                             VOXA_REG_REGISTERING, 0, 0,
                             &empty, &registering);
        }
    } else {
        pj_pool_t *tmp_pool;
        char host_buf[PJ_INET_ADDRSTRLEN];
        pj_in_addr addr;
        pj_sockaddr host_addr;
        const char *host_str = "127.0.0.1";

        if (tp_info.local_name.host.slen > 0 &&
            pj_inet_pton(pj_AF_INET(), &tp_info.local_name.host, &addr) ==
                PJ_SUCCESS &&
            addr.s_addr != 0) {
            if (pj_inet_ntop(pj_AF_INET(), &addr, host_buf, sizeof(host_buf)) ==
                PJ_SUCCESS) {
                host_str = host_buf;
            }
        } else if (pj_gethostip(pj_AF_INET(), &host_addr) == PJ_SUCCESS &&
                   host_addr.ipv4.sin_addr.s_addr != 0) {
            if (pj_inet_ntop(pj_AF_INET(), &host_addr.ipv4.sin_addr, host_buf,
                             sizeof(host_buf)) == PJ_SUCCESS) {
                host_str = host_buf;
            }
        }
        snprintf(local_uri, sizeof(local_uri), "sip:%s:%u",
                 host_str, actual_port);
        status = pjsua_acc_add_local(transport_id, PJ_TRUE, &acc_id);
        if (status != PJ_SUCCESS) {
            set_status_error(err_buf, err_cap,
                             "creating local account failed", status);
            goto on_error;
        }
        shim->acc_id = acc_id;

        tmp_pool = pjsua_pool_create("voxa-acc", 512, 512);
        if (tmp_pool == NULL) {
            set_error(err_buf, err_cap, "out of memory creating account pool");
            goto on_error;
        }
        status = pjsua_acc_get_config(acc_id, tmp_pool, &acc_cfg);
        if (status == PJ_SUCCESS) {
            format_name_addr(acc_id_uri, sizeof(acc_id_uri),
                             cfg->display_name, local_uri);
            acc_cfg.id = pj_str(acc_id_uri);
            acc_cfg.transport_id = PJSUA_INVALID_ID;
            acc_cfg.vid_cap_dev = shim->cap_dev_id;
            acc_cfg.vid_rend_dev = shim->remote_rend_id;
            acc_cfg.vid_in_auto_show = PJ_TRUE;
            acc_cfg.vid_out_auto_transmit = PJ_FALSE;
            status = pjsua_acc_modify(acc_id, &acc_cfg);
        }
        pj_pool_release(tmp_pool);
        if (status != PJ_SUCCESS) {
            set_status_error(err_buf, err_cap,
                             "configuring local account failed", status);
            goto on_error;
        }
    }

    status = pjsua_start();
    if (status != PJ_SUCCESS) {
        set_status_error(err_buf, err_cap, "pjsua_start failed", status);
        goto on_error;
    }

    copy_string(shim->local_uri, sizeof(shim->local_uri), local_uri);
    copy_string(out_local_uri, local_uri_cap, local_uri);
    *out_shim = shim;

    if (!cfg->is_registrar) {
        pj_str_t empty = { NULL, 0 };
        pj_str_t disabled = pj_str("local account");
        emit_event_pjstr(shim, VOXA_EV_REG_STATE, VOXA_REG_DISABLED, 0, 0,
                         &empty, &disabled);
    }
    return 0;

on_error:
    pjsua_destroy();
    g_shim = NULL;
    free(shim);
    if (out_shim != NULL) {
        *out_shim = NULL;
    }
    return -1;
}

void voxa_shim_shutdown(VoxaShim *shim) {
    if (shim == NULL) {
        return;
    }
    stop_local_preview(shim);
    if (shim->active_call_id != PJSUA_INVALID_ID) {
        pjsua_call_hangup(shim->active_call_id, 0, NULL, NULL);
    }
    pjsua_call_hangup_all();
    pjsua_destroy();
    g_shim = NULL;
    free(shim);
}

int voxa_shim_dial(
    VoxaShim *shim,
    const char *target_uri,
    int with_video,
    char *err_buf,
    size_t err_cap
) {
    char target_buf[512];
    const char *effective_target;
    pjsua_call_setting opt;
    pjsua_call_id call_id = PJSUA_INVALID_ID;
    pj_str_t target;
    pj_status_t status;
    int effective_video;

    if (shim == NULL || target_uri == NULL || target_uri[0] == '\0') {
        if (shim != NULL && shim->active_call_id == PJSUA_INVALID_ID) {
            emit_call_idle(shim);
        }
        set_error(err_buf, err_cap, "invalid dial target");
        return -1;
    }
    if (shim->active_call_id != PJSUA_INVALID_ID) {
        set_error(err_buf, err_cap, "a call is already active");
        return -1;
    }

    effective_video = (with_video && shim->video_enabled) ? 1 : 0;
    pjsua_call_setting_default(&opt);
    opt.aud_cnt = 1;
    opt.vid_cnt = effective_video ? 1 : 0;
    opt.txt_cnt = 0;

    effective_target = apply_default_transport(shim, target_uri, target_buf,
                                               sizeof(target_buf));
    target = pj_str((char *)effective_target);
    shim->mic_muted = 0;
    shim->camera_enabled = effective_video ? 1 : 0;
    shim->last_state_call_id = PJSUA_INVALID_ID;
    shim->last_state_phase = -1;
    shim->last_state_has_video = -1;
    shim->last_state_peer[0] = '\0';
    shim->remote_pai_name[0] = '\0';

    status = pjsua_call_make_call(shim->acc_id, &target, &opt, NULL, NULL,
                                  &call_id);
    if (status != PJ_SUCCESS) {
        emit_call_idle(shim);
        set_status_error(err_buf, err_cap, "making call failed", status);
        return -1;
    }
    shim->active_call_id = call_id;

    if (effective_video && shim->camera_enabled) {
        if (ensure_local_preview(shim) != PJ_SUCCESS) {
            PJ_LOG(2, ("voxa-pjsip", "Unable to start local preview for call %d",
                       call_id));
        }
    }

    {
        pjsua_call_info ci;
        if (pjsua_call_get_info(call_id, &ci) == PJ_SUCCESS) {
            if (ci.state == PJSIP_INV_STATE_CALLING ||
                ci.state == PJSIP_INV_STATE_EARLY ||
                ci.state == PJSIP_INV_STATE_CONFIRMED) {
                int phase = ci.state == PJSIP_INV_STATE_CONFIRMED
                                ? VOXA_CALL_CONFIRMED
                                : (ci.state == PJSIP_INV_STATE_EARLY
                                       ? VOXA_CALL_RINGING
                                       : VOXA_CALL_DIALING);
                emit_call_state_once(shim, &ci, phase);
            } else {
                emit_call_state_once(shim, &ci, VOXA_CALL_DIALING);
            }
        }
    }
    return 0;
}

int voxa_shim_accept(
    VoxaShim *shim,
    int with_video,
    char *err_buf,
    size_t err_cap
) {
    pjsua_call_setting opt;
    pjsua_call_info ci;
    pj_status_t status;
    int offer_has_video = 0;
    int effective_video;

    if (shim == NULL || shim->active_call_id == PJSUA_INVALID_ID) {
        set_error(err_buf, err_cap, "no incoming call to accept");
        return -1;
    }
    if (pjsua_call_get_info(shim->active_call_id, &ci) != PJ_SUCCESS) {
        set_error(err_buf, err_cap, "unable to inspect incoming call");
        return -1;
    }
    offer_has_video = ci.rem_vid_cnt > 0 ? 1 : 0;
    effective_video = (with_video && shim->video_enabled && offer_has_video) ? 1 : 0;
    shim->camera_enabled = effective_video ? 1 : 0;
    if (effective_video) {
        if (ensure_local_preview(shim) != PJ_SUCCESS) {
            PJ_LOG(2, ("voxa-pjsip", "Unable to start local preview for call %d",
                       shim->active_call_id));
        }
    }

    pjsua_call_setting_default(&opt);
    opt.aud_cnt = 1;
    opt.vid_cnt = effective_video ? 1 : 0;
    opt.txt_cnt = 0;

    if (shim->display_name[0] != '\0' && shim->local_uri[0] != '\0') {
        char pai_val[512];
        pjsua_msg_data msg_data;
        pjsip_generic_string_hdr pai_hdr;
        pj_str_t hname = pj_str("P-Asserted-Identity");
        pj_str_t hvalue;

        format_name_addr(pai_val, sizeof(pai_val), shim->display_name,
                         shim->local_uri);
        hvalue = pj_str(pai_val);
        pjsua_msg_data_init(&msg_data);
        pjsip_generic_string_hdr_init2(&pai_hdr, &hname, &hvalue);
        pj_list_push_back(&msg_data.hdr_list, &pai_hdr);
        status = pjsua_call_answer2(shim->active_call_id, &opt, 200, NULL,
                                    &msg_data);
    } else {
        status = pjsua_call_answer2(shim->active_call_id, &opt, 200, NULL,
                                    NULL);
    }
    if (status != PJ_SUCCESS) {
        set_status_error(err_buf, err_cap, "answering call failed", status);
        return -1;
    }
    return 0;
}

int voxa_shim_hangup_or_reject(
    VoxaShim *shim,
    char *err_buf,
    size_t err_cap
) {
    pj_status_t status;

    if (shim == NULL) {
        set_error(err_buf, err_cap, "invalid shim");
        return -1;
    }
    if (shim->active_call_id == PJSUA_INVALID_ID) {
        emit_call_idle(shim);
        return 0;
    }
    status = pjsua_call_hangup(shim->active_call_id, 0, NULL, NULL);
    if (status != PJ_SUCCESS) {
        set_status_error(err_buf, err_cap, "hanging up call failed", status);
        return -1;
    }
    return 0;
}

int voxa_shim_set_mic_muted(
    VoxaShim *shim,
    int muted,
    char *err_buf,
    size_t err_cap
) {
    pjsua_call_info ci;
    unsigned i;

    if (shim == NULL) {
        set_error(err_buf, err_cap, "invalid shim");
        return -1;
    }
    shim->mic_muted = muted ? 1 : 0;
    if (shim->active_call_id == PJSUA_INVALID_ID) {
        return 0;
    }
    if (pjsua_call_get_info(shim->active_call_id, &ci) != PJ_SUCCESS) {
        return 0;
    }
    for (i = 0; i < ci.media_cnt; ++i) {
        if (ci.media[i].type == PJMEDIA_TYPE_AUDIO &&
            ci.media[i].status == PJSUA_CALL_MEDIA_ACTIVE) {
            apply_mic_muted(shim, ci.media[i].stream.aud.conf_slot);
        }
    }
    return 0;
}

int voxa_shim_set_camera_enabled(
    VoxaShim *shim,
    int enabled,
    char *err_buf,
    size_t err_cap
) {
    pjsua_call_info ci;
    int has_video = 0;
    unsigned i;
    pj_status_t status;

    if (shim == NULL) {
        set_error(err_buf, err_cap, "invalid shim");
        return -1;
    }
    shim->camera_enabled = enabled ? 1 : 0;

    if (shim->active_call_id == PJSUA_INVALID_ID) {
        if (!enabled) {
            stop_local_preview(shim);
        }
        return 0;
    }
    if (pjsua_call_get_info(shim->active_call_id, &ci) == PJ_SUCCESS) {
        for (i = 0; i < ci.media_cnt; ++i) {
            if (ci.media[i].type == PJMEDIA_TYPE_VIDEO &&
                ci.media[i].status == PJSUA_CALL_MEDIA_ACTIVE) {
                has_video = 1;
            }
        }
    }
    if (!enabled) {
        if (has_video) {
            pjsua_call_set_vid_strm(
                shim->active_call_id,
                PJSUA_CALL_VID_STRM_STOP_TRANSMIT, NULL);
        }
        stop_local_preview(shim);
        return 0;
    }

    if (!shim->video_enabled || !has_video) {
        return 0;
    }
    if (ensure_local_preview(shim) != PJ_SUCCESS) {
        PJ_LOG(2, ("voxa-pjsip", "Unable to start local preview"));
    }
    status = pjsua_call_set_vid_strm(
        shim->active_call_id,
        PJSUA_CALL_VID_STRM_START_TRANSMIT, NULL);
    if (status != PJ_SUCCESS) {
        PJ_LOG(2, ("voxa-pjsip",
                   "Unable to start video transmit for call %d (status=%d)",
                   shim->active_call_id, status));
    }
    return 0;
}

int voxa_shim_send_message(
    VoxaShim *shim,
    const char *target_uri,
    const char *markdown,
    char *err_buf,
    size_t err_cap
) {
    char target_buf[512];
    const char *effective_target;
    pj_str_t to;
    pj_str_t mime;
    pj_str_t content;
    pj_status_t status;

    if (shim == NULL || target_uri == NULL || target_uri[0] == '\0') {
        set_error(err_buf, err_cap, "invalid message target");
        return -1;
    }
    if (markdown == NULL) {
        markdown = "";
    }
    effective_target = apply_default_transport(shim, target_uri, target_buf,
                                               sizeof(target_buf));
    to = pj_str((char *)effective_target);
    mime = pj_str("text/plain");
    content = pj_str((char *)markdown);
    status = pjsua_im_send(shim->acc_id, &to, &mime, &content, NULL, NULL);
    if (status != PJ_SUCCESS) {
        set_status_error(err_buf, err_cap, "sending message failed", status);
        return -1;
    }
    return 0;
}

int voxa_shim_poll(VoxaShim *shim, int timeout_ms) {
    unsigned wait_ms;

    if (shim == NULL) {
        return -1;
    }
    wait_ms = timeout_ms > 0 ? (unsigned)timeout_ms : 0;
    if (pjsua_handle_events(wait_ms) < 0) {
        return -1;
    }
    return 0;
}
