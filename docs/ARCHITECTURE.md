# Voxa Architecture

## Crate Topology

```text
voxa-core  (contracts, FrameSlot, config, URI normalization, SessionStore)
   ├── voxa-sip  (C shim over PJSIP 2.18, SipActor thread, loopback tests)
   └── voxa-ui   (Slint 1.19.1 frontend, mock_preview example)
         └── voxa-app  (CLI, coordinator loop, engine lifecycle, deploy/, README)
```

- `voxa-core::contracts` and `voxa-core::frame` are frozen boundaries so `core`, `sip`, `ui`, and `app` compile and develop independently.
- `voxa-ui` depends only on `contracts` and `frame` (`UiChannels`), never on `voxa-sip` or C libraries.
- `voxa-app` owns the shared `Arc<FrameSlot>` pair (`local_video`, `remote_video`) so video buffers survive `PjsipEngine` reconfigurations.

## Thread Model

1. **Main Thread (`voxa-ui`)**: Runs the Slint event loop. Receives `UiViewUpdate` via `slint::invoke_from_event_loop` and pulls `FrameSlot::read_rgb8_if_newer` on coalesced wakeups.
2. **Coordinator Thread (`voxa-app`)**: Bridges `UiIntent` and `SipEvent` through `SessionStore`, owns config persistence, and manages `Box<dyn SipBackend>` restart ordering.
3. **SipActor Thread (`voxa-sip`)**: Single pinned OS thread owning all `voxa_shim_*` calls and polling `voxa_shim_poll`.
4. **PJSIP Internal Threads (C)**: Run SIP transport, audio/video clocks, and callbacks (`on_event`, `on_frame`).

## Critical Invariants

- **CPU planar I420 video pipeline**: `PJMEDIA` (`pjmedia_frame.buf`) delivers CPU-accessible planar I420 frames rather than GPU handles (`CVPixelBuffer` / `dma-buf` / DXGI). Custom `pjmedia_vid_dev_factory::put_frame` copies Y/U/V planes into `FrameSlot` before returning.
- **Latest-frame overwrite, zero backlog**: `FrameSlot` holds at most one unread I420 frame and increments an `AtomicU64` sequence on each write or clear. Overwritten frames skip `yuv` SIMD I420->RGB8 conversion entirely, preventing unbounded latency when UI rendering lags. Wake callbacks run outside the internal mutex.
- **PJSIP thread registration**: `pjsua` asserts `pj_thread_is_registered()`. Every `voxa_shim_*` function runs exclusively on the pinned `SipActor` thread. Callbacks invoked from PJSIP threads must be non-blocking and must never call back into `voxa_shim_*` synchronously.
- **Process-global `pjsua` singleton**: `pjsua_var` is a C static global; at most one `PjsipEngine` may exist per OS process. Reconfiguration must complete `voxa_shim_shutdown` (and join `SipActor`) before calling `voxa_shim_init` again. Multi-peer integration tests in `voxa-sip` must spawn separate OS child processes.
- **1v1 busy limit**: `max_calls` is configured above 1 (e.g., 4) only so PJSIP can accept incoming `INVITE`s while busy and reply `486 Busy Here` immediately without overwriting the active call or `remote_video` `FrameSlot`.
- **Custom PJSIP 2.18 build**: Distro and Nixpkgs `pjproject` packages disable video (`PJMEDIA_HAS_VIDEO=0`). `flake.nix` builds `pjproject 2.18` with `PJ_WITH_CXX=ON` (required for `openh264.cpp`), `PJMEDIA_WITH_VIDEO=ON`, `PJMEDIA_WITH_LIBYUV=ON`, `OPUS`, `OPEN_H264`, `VPX`, `V4L2`, and `ALSA`, while keeping `PJ_BUILD_PJSUA2=OFF`.

## Scope Exclusions & Future Work

- **v1 exclusions**: Desktop screen sharing, TURN relay servers, and cross-restart persistence of call logs or chat history (only `config.toml` persists, written atomically with mode `0600`).
- **Future work**:
  - Multi-party audio/video mixing (SFU/MCU or Client Mesh, dynamic `FrameSlot` map, optional `unstable-wgpu-*` WGSL YUV shader pass).
  - Rich chat attachments (image/file transfer over out-of-band HTTP or MSRP).
  - Call recording and encrypted transport/media (SRTP and SIPS TLS).
