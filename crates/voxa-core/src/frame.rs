use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use yuv::{YuvPlanarImage, YuvRange, YuvStandardMatrix, yuv420_to_rgb};

type WakeCallback = Arc<dyn Fn() + Send + Sync + 'static>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct I420Frame {
    pub width: u32,
    pub height: u32,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

struct FrameSlotState {
    frame: Option<Arc<I420Frame>>,
    on_frame: Option<WakeCallback>,
}

/// Single-slot latest-frame video buffer bridging PJSIP I420 output and the UI thread.
///
/// New frames overwrite unread older frames so slow consumers drop frames instead of
/// accumulating latency. Conversion from I420 to RGB8 happens lazily on read.
pub struct FrameSlot {
    seq: AtomicU64,
    state: Mutex<FrameSlotState>,
}

impl FrameSlot {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            seq: AtomicU64::new(0),
            state: Mutex::new(FrameSlotState {
                frame: None,
                on_frame: None,
            }),
        })
    }

    pub fn set_on_frame<F>(&self, callback: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.on_frame = Some(Arc::new(callback));
    }

    pub fn clear_on_frame(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.on_frame = None;
    }

    pub fn latest_seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_i420(
        &self,
        width: u32,
        height: u32,
        y: &[u8],
        u: &[u8],
        v: &[u8],
        y_stride: usize,
        u_stride: usize,
        v_stride: usize,
    ) -> Result<u64, String> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(format!("I420 frame dimensions must be non-zero even numbers, got {width}x{height}"));
        }

        let w = width as usize;
        let h = height as usize;
        let cw = w / 2;
        let ch = h / 2;

        let y_packed = copy_plane(y, y_stride, w, h, "Y")?;
        let u_packed = copy_plane(u, u_stride, cw, ch, "U")?;
        let v_packed = copy_plane(v, v_stride, cw, ch, "V")?;

        let (new_seq, wake) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.frame = Some(Arc::new(I420Frame {
                width,
                height,
                y: y_packed,
                u: u_packed,
                v: v_packed,
            }));
            let new_seq = self.seq.fetch_add(1, Ordering::AcqRel) + 1;
            (new_seq, guard.on_frame.clone())
        };

        // Invoke callback outside the mutex so observers can safely call read_rgb8_if_newer.
        if let Some(cb) = wake {
            cb();
        }
        Ok(new_seq)
    }

    /// Returns `None` when no update occurred since `last_seq`,
    /// `Some((seq, None))` when cleared, or `Some((seq, Some(frame)))` for a new packed I420 frame.
    pub fn read_i420_if_newer(&self, last_seq: u64) -> Option<(u64, Option<Arc<I420Frame>>)> {
        let current = self.seq.load(Ordering::Acquire);
        if current == last_seq {
            return None;
        }
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let seq = self.seq.load(Ordering::Acquire);
        Some((seq, guard.frame.clone()))
    }

    /// Returns `None` when no update occurred since `last_seq`,
    /// `Some((seq, None))` when cleared, or `Some((seq, Some(frame)))` for a new frame.
    pub fn read_rgb8_if_newer(&self, last_seq: u64) -> Option<(u64, Option<RgbFrame>)> {
        let (seq, maybe_frame) = self.read_i420_if_newer(last_seq)?;
        let Some(src) = maybe_frame else {
            return Some((seq, None));
        };

        let w = src.width;
        let h = src.height;
        let planar = YuvPlanarImage {
            y_plane: &src.y,
            y_stride: w,
            u_plane: &src.u,
            u_stride: w / 2,
            v_plane: &src.v,
            v_stride: w / 2,
            width: w,
            height: h,
        };

        let rgb_stride = w.checked_mul(3)?;
        let mut pixels = vec![0u8; (rgb_stride as usize).checked_mul(h as usize)?];
        yuv420_to_rgb(
            &planar,
            &mut pixels,
            rgb_stride,
            YuvRange::Limited,
            YuvStandardMatrix::Bt601,
        )
        .ok()?;

        Some((
            seq,
            Some(RgbFrame {
                width: w,
                height: h,
                pixels,
            }),
        ))
    }

    pub fn clear(&self) {
        let wake = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.frame = None;
            self.seq.fetch_add(1, Ordering::AcqRel);
            guard.on_frame.clone()
        };

        if let Some(cb) = wake {
            cb();
        }
    }
}

fn copy_plane(
    src: &[u8],
    stride: usize,
    row_bytes: usize,
    rows: usize,
    name: &str,
) -> Result<Vec<u8>, String> {
    if stride < row_bytes {
        return Err(format!("{name} plane stride {stride} < row width {row_bytes}"));
    }
    let required = (rows - 1)
        .checked_mul(stride)
        .and_then(|offset| offset.checked_add(row_bytes))
        .ok_or_else(|| format!("{name} plane size overflow"))?;
    if src.len() < required {
        return Err(format!(
            "{name} plane buffer too short: len {} < required {required}",
            src.len()
        ));
    }

    let mut dst = Vec::with_capacity(row_bytes * rows);
    for row in 0..rows {
        let start = row * stride;
        dst.extend_from_slice(&src[start..start + row_bytes]);
    }
    Ok(dst)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn overwrites_older_frame_and_notifies_listener() {
        let slot = FrameSlot::new();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = wakes.clone();
        slot.set_on_frame(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        });

        let y1 = [16u8; 4 * 4];
        let u1 = [128u8; 2 * 2];
        let v1 = [128u8; 2 * 2];
        let seq1 = slot.push_i420(4, 4, &y1, &u1, &v1, 4, 2, 2).unwrap();

        let y2 = [235u8; 4 * 4];
        let seq2 = slot.push_i420(4, 4, &y2, &u1, &v1, 4, 2, 2).unwrap();

        assert!(seq2 > seq1);
        assert_eq!(wakes.load(Ordering::SeqCst), 2);

        let (read_seq, frame) = slot.read_rgb8_if_newer(0).expect("new frame expected");
        assert_eq!(read_seq, seq2);
        let rgb = frame.expect("rgb frame expected");
        assert_eq!((rgb.width, rgb.height, rgb.pixels.len()), (4, 4, 48));
        assert!(rgb.pixels.iter().all(|&c| c > 240));
        assert!(slot.read_rgb8_if_newer(read_seq).is_none());
    }

    #[test]
    fn handles_padded_strides_and_clear() {
        let slot = FrameSlot::new();
        let y = [
            16u8, 16, 99, 99, // row 0 with 2 padding bytes
            16, 16, 99, 99,   // row 1
        ];
        let u = [128u8, 99];
        let v = [128u8, 99];

        let seq = slot.push_i420(2, 2, &y, &u, &v, 4, 2, 2).unwrap();
        let (_, frame) = slot.read_rgb8_if_newer(0).unwrap();
        let rgb = frame.unwrap();
        assert!(rgb.pixels.iter().all(|&c| c < 10));

        slot.clear();
        let (cleared_seq, cleared_frame) = slot.read_rgb8_if_newer(seq).unwrap();
        assert!(cleared_seq > seq);
        assert!(cleared_frame.is_none());
    }

    #[test]
    fn read_i420_if_newer_returns_latest_frame_and_clear() {
        let slot = FrameSlot::new();
        let u = [128u8; 2 * 2];
        let v = [128u8; 2 * 2];

        let seq1 = slot.push_i420(4, 4, &[16u8; 16], &u, &v, 4, 2, 2).unwrap();
        let seq2 = slot.push_i420(4, 4, &[235u8; 16], &u, &v, 4, 2, 2).unwrap();
        assert!(seq2 > seq1);

        let (read_seq, frame) = slot.read_i420_if_newer(0).expect("new i420 frame expected");
        assert_eq!(read_seq, seq2);
        let i420 = frame.expect("i420 frame expected");
        assert_eq!((i420.width, i420.height), (4, 4));
        assert!(i420.y.iter().all(|&b| b == 235));
        assert!(slot.read_i420_if_newer(read_seq).is_none());

        slot.clear();
        let (cleared_seq, cleared) = slot.read_i420_if_newer(read_seq).unwrap();
        assert!(cleared_seq > read_seq);
        assert!(cleared.is_none());
    }

    #[test]
    fn rejects_invalid_dimensions_and_short_buffers() {
        let slot = FrameSlot::new();
        let err = slot.push_i420(3, 2, &[0; 6], &[0; 2], &[0; 2], 3, 2, 2);
        assert!(err.is_err());

        let err = slot.push_i420(4, 4, &[0; 8], &[0; 4], &[0; 4], 4, 2, 2);
        assert!(err.is_err());
    }
}
