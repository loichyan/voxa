# Voxa Architecture

## Crate Topology

```text
voxa-core  (contracts, FrameSlot, config, URI normalization, SessionStore)
   ├── voxa-sip  (C shim over PJSIP 2.18, SipActor thread, loopback tests)
   └── voxa-ui   (Slint 1.19.1 frontend, mock_preview example)
         └── voxa-app  (CLI, coordinator loop, engine lifecycle, deploy/, README)
```

- `voxa-core::contracts` and `voxa-core::frame` define the shared boundaries that decouple `voxa-sip`, `voxa-ui`, and `voxa-app`.
- `voxa-ui` depends only on `contracts` and `frame` (`UiChannels`), never on `voxa-sip` or C libraries.
- `voxa-app` owns the shared `Arc<FrameSlot>` pair (`local_video`, `remote_video`) so video buffers survive `PjsipEngine` reconfigurations.

## Thread Model

1. **Main Thread (`voxa-ui`)**: Runs the Slint event loop. Prefers `renderer-femtovg-wgpu` (`unstable-wgpu-30` -> Vulkan / Metal / DX12) unless `SLINT_BACKEND` is explicitly set (Windows defaults WGPU to `DX12` with `DxgiFromHwnd` unless overridden via `WGPU_BACKEND` / `WGPU_DX12_PRESENTATION_SYSTEM`), falling back to OpenGL / Software when unavailable. Under WGPU, `RenderingState::RenderingSetup` initializes `GpuVideoPipeline` and coalesced `invoke_from_event_loop` wakeups (outside `draw_contents()`) pull packed `Arc<I420Frame>` values via `FrameSlot::read_i420_if_newer` and execute a WGSL I420->RGBA pass (with horizontal mirroring for local preview) into ping-ponged `Rgba8Unorm` textures wrapped via `Image::try_from`. On fallback renderers, the same wakeup pulls `FrameSlot::read_rgb8_if_newer` and mirrors local previews on CPU.
2. **Coordinator Thread (`voxa-app`)**: Bridges `UiIntent` and `SipEvent` through `SessionStore`, owns `config.toml` and `contacts.toml` persistence, and manages `Box<dyn SipBackend>` restart ordering.
3. **SipActor Thread (`voxa-sip`)**: Single pinned OS thread owning all `voxa_shim_*` calls and polling `voxa_shim_poll`.
4. **PJSIP Internal Threads (C)**: Run SIP transport, audio/video clocks, and callbacks (`on_event`, `on_frame`).

## Critical Invariants

- **CPU planar I420 video pipeline**: `PJMEDIA` (`pjmedia_frame.buf`) delivers CPU-accessible planar I420 frames rather than GPU handles (`CVPixelBuffer` / `dma-buf` / DXGI). Custom `pjmedia_vid_dev_factory::put_frame` copies Y/U/V planes into `FrameSlot` before returning. On WGPU backends, Y/U/V planes upload directly as `R8Unorm` textures and convert to `Rgba8Unorm` on the GPU via WGSL; codec hardware acceleration is enabled via Apple VideoToolbox H.264 on macOS (`PJMEDIA_WITH_VID_TOOLBOX_CODEC=ON`), while Linux and Windows use OpenH264/VP8.
- **Latest-frame overwrite, zero backlog**: `FrameSlot` holds at most one unread `Arc<I420Frame>` and increments an `AtomicU64` sequence on each write or clear. Overwritten frames skip both GPU shader conversion and `yuv` SIMD I420->RGB8 conversion, preventing unbounded latency when UI rendering lags. Wake callbacks run outside the internal mutex.
- **PJSIP thread registration**: `pjsua` asserts `pj_thread_is_registered()`. Every `voxa_shim_*` function runs exclusively on the pinned `SipActor` thread. Callbacks invoked from PJSIP threads must be non-blocking and must never call back into `voxa_shim_*` synchronously.
- **Process-global `pjsua` singleton**: `pjsua_var` is a C static global; at most one `PjsipEngine` may exist per OS process. Reconfiguration must complete `voxa_shim_shutdown` (and join `SipActor`) before calling `voxa_shim_init` again. Multi-peer integration tests in `voxa-sip` must spawn separate OS child processes.
- **1v1 busy limit**: `max_calls` is configured above 1 (e.g., 4) only so PJSIP can accept incoming `INVITE`s while busy and reply `486 Busy Here` immediately without overwriting the active call or `remote_video` `FrameSlot`.
- **SIP transport & callee display-name sync**: `voxa-sip` always tries to bind both UDP and TCP transports; `SipTransport::Auto` lets PJSIP auto-switch requests `>= 1300 B` to TCP, `Udp` sets `disable_tcp_switch = PJ_TRUE`, and `Tcp` fails init if TCP bind fails and appends `;transport=tcp` to `reg_uri` and outbound targets without an explicit `;transport=`. Explicit URI `;transport=tcp|udp` parameters take precedence over `config.transport`. Callees attach `P-Asserted-Identity` on `200 OK` (without enlarging caller `INVITE`s), and callers update the peer display name from `P-Asserted-Identity` / `Remote-Party-ID` across `on_call_state` and `on_call_tsx_state`.
- **Custom PJSIP 2.18 build**: Distro and Nixpkgs `pjproject` packages disable video (`PJMEDIA_HAS_VIDEO=0`). `flake.nix` builds `pjproject 2.18` with `PJ_WITH_CXX=ON` (required for `openh264.cpp`), `PJMEDIA_WITH_VIDEO=ON`, `PJMEDIA_WITH_LIBYUV=ON`, `OPUS`, `OPEN_H264`, `VPX`, `V4L2`, and `ALSA`, while keeping `PJ_BUILD_PJSUA2=OFF`.

## Scope Exclusions & Future Work

- **v1 exclusions**: Desktop screen sharing, TURN relay servers, and cross-restart persistence of call logs or chat history (only `config.toml` and `contacts.toml` / `<stem>.contacts.toml` persist, written atomically with mode `0600`).
- **Future work**:
  - Multi-party audio/video mixing (SFU/MCU or Client Mesh, dynamic `FrameSlot` map).
  - Rich chat attachments (image/file transfer over out-of-band HTTP or MSRP).
  - Call recording and encrypted transport/media (SRTP and SIPS TLS).
