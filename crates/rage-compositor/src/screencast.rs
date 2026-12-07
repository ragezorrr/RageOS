//! Screen capture and live video streaming for Wayland clients and `org.freedesktop.impl.portal.ScreenCast`:
//! - `zwlr_screencopy_manager_v1`
//! - `ext_image_copy_capture_manager_v1` + `ext_image_capture_source_v1`
//! - Native PipeWire `Video/Source` streams (`pipewire 0.10`) controlled via `org.rageos.Shell`

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use pipewire as pw;
use pw::{
    properties::properties,
    spa::{
        self,
        param::video::VideoFormat,
        pod::{serialize::PodSerializer, Pod, Value},
        utils::Fraction,
    },
    stream::StreamFlags,
};
use smithay::{
    backend::renderer::{
        element::RenderElement,
        gles::GlesRenderer,
    },
    output::Output,
    reexports::wayland_server::{
        protocol::{wl_buffer::WlBuffer, wl_output::WlOutput, wl_shm},
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    },
    wayland::{
        foreign_toplevel_list::ForeignToplevelHandle,
        shm::with_buffer_contents_mut,
    },
};
use tracing::{info, warn};
use wayland_protocols::ext::{
    image_capture_source::v1::server::{
        ext_foreign_toplevel_image_capture_source_manager_v1::{
            self, ExtForeignToplevelImageCaptureSourceManagerV1,
        },
        ext_image_capture_source_v1::{self, ExtImageCaptureSourceV1},
        ext_output_image_capture_source_manager_v1::{self, ExtOutputImageCaptureSourceManagerV1},
    },
    image_copy_capture::v1::server::{
        ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
        ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1, FailureReason},
        ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
        ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
    },
};
use wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self, Flags as ScreencopyFlags, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
};

use crate::state::{capture_offscreen_elements_rgba, window_key, RageState};

static NEXT_CAPTURE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub enum CaptureSourceKind {
    Output(String),
    Toplevel(String),
}

struct PendingWlrFrame {
    frame: ZwlrScreencopyFrameV1,
    output_name: String,
    width: u32,
    height: u32,
    crop: Option<(u32, u32, u32, u32)>,
    buffer: Option<WlBuffer>,
}

struct ExtSessionEntry {
    session: ExtImageCopyCaptureSessionV1,
    source: CaptureSourceKind,
    stopped: bool,
}

struct PendingExtFrame {
    session_id: u64,
    frame: ExtImageCopyCaptureFrameV1,
    source: CaptureSourceKind,
    buffer: Option<WlBuffer>,
    ready_to_capture: bool,
}

#[derive(Clone, Copy)]
enum PipeWireCmd {
    PushFrame,
    Stop,
}

struct ActivePipeWireStream {
    id: String,
    target_output: String,
    width: u32,
    height: u32,
    latest_bgra: Arc<Mutex<(u32, u32, Vec<u8>)>>,
    pw_tx: pw::channel::Sender<PipeWireCmd>,
    last_push: Instant,
}

/// Manages active screencopy, `ext_image_copy_capture`, and PipeWire ScreenCast streams.
#[derive(Default)]
pub struct ScreenCastManager {
    pending_wlr: Vec<PendingWlrFrame>,
    ext_sessions: HashMap<u64, ExtSessionEntry>,
    pending_ext: Vec<PendingExtFrame>,
    pw_streams: Vec<ActivePipeWireStream>,
}

impl ScreenCastManager {
    pub fn has_pending_work_for(&self, output_name: &str) -> bool {
        let has_wlr = self
            .pending_wlr
            .iter()
            .any(|p| p.buffer.is_some() && p.output_name == output_name && p.frame.is_alive());
        let has_ext = self.pending_ext.iter().any(|p| {
            p.ready_to_capture
                && p.buffer.is_some()
                && p.frame.is_alive()
                && match &p.source {
                    CaptureSourceKind::Output(n) => n == output_name,
                    CaptureSourceKind::Toplevel(_) => true,
                }
        });
        let has_pw = self.pw_streams.iter().any(|s| {
            (s.target_output.is_empty() || s.target_output == output_name)
                && s.last_push.elapsed() >= Duration::from_millis(32)
        });
        has_wlr || has_ext || has_pw
    }

    pub fn stop_stream(&mut self, stream_id: &str) -> bool {
        let before = self.pw_streams.len();
        self.pw_streams.retain(|s| {
            if s.id == stream_id {
                let _ = s.pw_tx.send(PipeWireCmd::Stop);
                false
            } else {
                true
            }
        });
        self.pw_streams.len() != before
    }

    /// Starts a live PipeWire video stream and returns `(stream_id, node_id)`.
    pub fn start_stream(
        &mut self,
        target_output: String,
        width: u32,
        height: u32,
    ) -> Result<(String, u32), String> {
        let w = width.max(64);
        let h = height.max(64);
        let stream_num = NEXT_CAPTURE_ID.fetch_add(1, Ordering::Relaxed);
        let stream_id = format!("rage-sc-{stream_num}");
        let latest_bgra = Arc::new(Mutex::new((w, h, vec![0u8; (w as usize) * (h as usize) * 4])));
        let latest_worker = latest_bgra.clone();
        let (pw_tx, pw_rx) = pw::channel::channel::<PipeWireCmd>();
        let (node_tx, node_rx) = mpsc::channel::<Result<u32, String>>();
        let stream_name = format!("RageOS ScreenCast {}", if target_output.is_empty() { "Display" } else { &target_output });

        std::thread::Builder::new()
            .name(format!("rage-pw-{stream_num}"))
            .spawn(move || {
                run_pipewire_stream_thread(stream_name, w, h, latest_worker, pw_rx, node_tx);
            })
            .map_err(|e| format!("spawn pipewire thread failed: {e}"))?;

        let node_id = node_rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| "Timed out waiting for PipeWire stream node_id".to_string())??;

        self.pw_streams.push(ActivePipeWireStream {
            id: stream_id.clone(),
            target_output,
            width: w,
            height: h,
            latest_bgra,
            pw_tx,
            last_push: Instant::now() - Duration::from_secs(1),
        });
        info!(%stream_id, node_id, width = w, height = h, "Started PipeWire ScreenCast stream");
        Ok((stream_id, node_id))
    }
}

fn run_pipewire_stream_thread(
    stream_name: String,
    width: u32,
    height: u32,
    latest_bgra: Arc<Mutex<(u32, u32, Vec<u8>)>>,
    pw_rx: pw::channel::Receiver<PipeWireCmd>,
    node_tx: mpsc::Sender<Result<u32, String>>,
) {
    pw::init();
    let Ok(mainloop) = pw::main_loop::MainLoopRc::new(None) else {
        let _ = node_tx.send(Err("MainLoop init failed".into()));
        return;
    };
    let Ok(context) = pw::context::ContextRc::new(&mainloop, None) else {
        let _ = node_tx.send(Err("PipeWire Context init failed".into()));
        return;
    };
    let Ok(core) = context.connect_rc(None) else {
        let _ = node_tx.send(Err("PipeWire daemon connection failed".into()));
        return;
    };
    let Ok(stream) = pw::stream::StreamRc::new(
        core,
        &stream_name,
        properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Source",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    ) else {
        let _ = node_tx.send(Err("PipeWire Stream creation failed".into()));
        return;
    };

    let node_tx_slot = Mutex::new(Some(node_tx));
    let latest_process = latest_bgra.clone();
    let _listener = stream
        .add_local_listener_with_user_data((width, height))
        .state_changed(move |stream, _, _old, new| {
            if matches!(
                new,
                pw::stream::StreamState::Paused | pw::stream::StreamState::Streaming
            ) {
                let nid = stream.node_id();
                if nid != pw::spa::sys::SPA_ID_INVALID && nid > 0 {
                    if let Ok(mut g) = node_tx_slot.lock() {
                        if let Some(tx) = g.take() {
                            let _ = tx.send(Ok(nid));
                        }
                    }
                }
            }
        })
        .process(move |stream, (cur_w, cur_h)| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let datas = buffer.datas_mut();
            if datas.is_empty() {
                return;
            }
            let Ok(guard) = latest_process.lock() else {
                return;
            };
            let (fw, fh, ref src) = *guard;
            *cur_w = fw;
            *cur_h = fh;
            let stride = fw.saturating_mul(4);
            let needed = (stride as usize).saturating_mul(fh as usize);
            let data = &mut datas[0];
            if let Some(dst) = data.data() {
                let copy_len = needed.min(src.len()).min(dst.len());
                dst[..copy_len].copy_from_slice(&src[..copy_len]);
                let chunk = data.chunk_mut();
                *chunk.offset_mut() = 0;
                *chunk.size_mut() = copy_len as u32;
                *chunk.stride_mut() = stride as i32;
            }
        })
        .register();

    let obj = pw::spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaType,
            Id,
            spa::param::format::MediaType::Video
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaSubtype,
            Id,
            spa::param::format::MediaSubtype::Raw
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle { width, height },
            spa::utils::Rectangle { width: 1, height: 1 },
            spa::utils::Rectangle { width: 8192, height: 8192 }
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction { num: 30, denom: 1 },
            Fraction { num: 0, denom: 1 },
            Fraction { num: 240, denom: 1 }
        ),
    );
    let Ok((cursor, _)) = PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj)) else {
        return;
    };
    let pod_bytes = cursor.into_inner();
    let Some(format_pod) = Pod::from_bytes(&pod_bytes) else {
        return;
    };
    let mut params = [format_pod];

    if let Err(err) = stream.connect(
        spa::utils::Direction::Output,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::ALLOC_BUFFERS | StreamFlags::DRIVER,
        &mut params,
    ) {
        warn!(?err, "PipeWire ScreenCast stream connect failed");
        return;
    }

    let loop_quit = mainloop.clone();
    let stream_trigger = stream.clone();
    let _attached = pw_rx.attach(mainloop.loop_(), move |cmd| match cmd {
        PipeWireCmd::PushFrame => {
            if let Some(mut buffer) = stream_trigger.dequeue_buffer() {
                let datas = buffer.datas_mut();
                if let (Some(data), Ok(guard)) = (datas.first_mut(), latest_bgra.lock()) {
                    let (fw, fh, ref src) = *guard;
                    let stride = fw.saturating_mul(4);
                    let needed = (stride as usize).saturating_mul(fh as usize);
                    if let Some(dst) = data.data() {
                        let copy_len = needed.min(src.len()).min(dst.len());
                        dst[..copy_len].copy_from_slice(&src[..copy_len]);
                        let chunk = data.chunk_mut();
                        *chunk.offset_mut() = 0;
                        *chunk.size_mut() = copy_len as u32;
                        *chunk.stride_mut() = stride as i32;
                    }
                }
            }
        }
        PipeWireCmd::Stop => {
            loop_quit.quit();
        }
    });

    mainloop.run();
}

/// Converts OpenGL RGBA (`Abgr8888`) bytes to little-endian BGRA (`Argb8888`/`Xrgb8888`),
/// or writes opaque black pixels when `blank_black` is true (e.g. during LockScreen).
pub(crate) fn swizzle_rgba_to_bgra(
    src_rgba: &[u8],
    src_w: u32,
    src_h: u32,
    crop: Option<(u32, u32, u32, u32)>,
    dst_bgra: &mut [u8],
    dst_stride: usize,
    blank_black: bool,
) -> (u32, u32) {
    let (cx, cy, cw, ch) = crop.unwrap_or((0, 0, src_w, src_h));
    let x0 = cx.min(src_w);
    let y0 = cy.min(src_h);
    let copy_w = cw.min(src_w.saturating_sub(x0));
    let copy_h = ch.min(src_h.saturating_sub(y0));
    let copy_w_px = copy_w as usize;

    for row in 0..copy_h as usize {
        let dst_row_off = row * dst_stride;
        if dst_row_off + copy_w_px * 4 > dst_bgra.len() {
            break;
        }
        if blank_black {
            for col in 0..copy_w_px {
                let d = dst_row_off + col * 4;
                dst_bgra[d] = 0;
                dst_bgra[d + 1] = 0;
                dst_bgra[d + 2] = 0;
                dst_bgra[d + 3] = 255;
            }
            continue;
        }
        let src_row_off = ((y0 as usize + row) * (src_w as usize) + (x0 as usize)) * 4;
        if src_row_off + copy_w_px * 4 > src_rgba.len() {
            break;
        }
        for col in 0..copy_w_px {
            let s = src_row_off + col * 4;
            let d = dst_row_off + col * 4;
            dst_bgra[d] = src_rgba[s + 2];
            dst_bgra[d + 1] = src_rgba[s + 1];
            dst_bgra[d + 2] = src_rgba[s];
            dst_bgra[d + 3] = src_rgba[s + 3];
        }
    }
    (copy_w, copy_h)
}

fn current_timestamp_parts() -> (u32, u32, u32) {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs();
    ((secs >> 32) as u32, (secs & 0xFFFF_FFFF) as u32, dur.subsec_nanos())
}

fn copy_to_wl_shm_buffer(
    buffer: &WlBuffer,
    src_rgba: &[u8],
    src_w: u32,
    src_h: u32,
    crop: Option<(u32, u32, u32, u32)>,
    blank_black: bool,
) -> Option<(u32, u32)> {
    with_buffer_contents_mut(buffer, |ptr, len, data| {
        if !matches!(
            data.format,
            wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888
        ) {
            return None;
        }
        let stride = data.stride.max(0) as usize;
        let offset = data.offset.max(0) as usize;
        let height = data.height.max(0) as usize;
        if offset >= len || stride < data.width.max(0) as usize * 4 || height == 0 {
            return None;
        }
        let slice = unsafe { std::slice::from_raw_parts_mut(ptr.add(offset), len - offset) };
        let eff_crop = crop.or(Some((
            0,
            0,
            (data.width.max(0) as u32).min(src_w),
            (data.height.max(0) as u32).min(src_h),
        )));
        Some(swizzle_rgba_to_bgra(
            src_rgba,
            src_w,
            src_h,
            eff_crop,
            slice,
            stride,
            blank_black,
        ))
    })
    .ok()
    .flatten()
}

impl RageState {
    /// Registers screen capture & copy globals (`zwlr_screencopy_manager_v1`,
    /// `ext_image_copy_capture_manager_v1`, `ext_output_image_capture_source_manager_v1`,
    /// and `ext_foreign_toplevel_image_capture_source_manager_v1`).
    pub(crate) fn init_capture_protocol_globals(dh: &DisplayHandle) {
        dh.create_global::<Self, ZwlrScreencopyManagerV1, ()>(3, ());
        dh.create_global::<Self, ExtImageCopyCaptureManagerV1, ()>(1, ());
        dh.create_global::<Self, ExtOutputImageCaptureSourceManagerV1, ()>(1, ());
        dh.create_global::<Self, ExtForeignToplevelImageCaptureSourceManagerV1, ()>(1, ());
    }

    /// Captures and delivers pending screencopy, `ext_image_copy_capture`, and PipeWire frames for `output`.
    #[allow(clippy::too_many_arguments)]
    pub fn flush_capture_requests<E: RenderElement<GlesRenderer>>(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
        phys_size: smithay::utils::Size<i32, smithay::utils::Physical>,
        out_scale: f64,
        clear_color: [f32; 4],
        elems: &[E],
        is_locked: bool,
    ) {
        let out_name = output.name();
        if !self.screencast.has_pending_work_for(&out_name) {
            return;
        }
        let w = phys_size.w.max(1) as u32;
        let h = phys_size.h.max(1) as u32;

        // LockScreen safety: never invoke unlocked desktop readback while session is locked.
        let captured = if is_locked {
            None
        } else {
            capture_offscreen_elements_rgba(
                renderer,
                phys_size,
                out_scale,
                clear_color,
                elems,
                None,
                false,
            )
        };
        let (src_w, src_h, src_rgba): (u32, u32, &[u8]) = match &captured {
            Some(c) => (c.width, c.height, &c.bytes),
            None => (w, h, &[]),
        };
        let blank_black = is_locked || captured.is_none();
        let (sec_hi, sec_lo, nsec) = current_timestamp_parts();

        // 1. Fulfill one-shot `zwlr_screencopy_frame_v1` requests.
        let mut remaining_wlr = Vec::new();
        for item in self.screencast.pending_wlr.drain(..) {
            if item.buffer.is_some() && item.output_name == out_name {
                if is_locked || captured.is_none() {
                    item.frame.failed();
                } else if let Some(buf) = &item.buffer {
                    if let Some((cw, ch)) =
                        copy_to_wl_shm_buffer(buf, src_rgba, src_w, src_h, item.crop, false)
                    {
                        item.frame.flags(ScreencopyFlags::empty());
                        if item.frame.version() >= 2 {
                            item.frame.damage(0, 0, cw, ch);
                        }
                        item.frame.ready(sec_hi, sec_lo, nsec);
                    } else {
                        item.frame.failed();
                    }
                }
            } else if item.frame.is_alive() {
                remaining_wlr.push(item);
            }
        }
        self.screencast.pending_wlr = remaining_wlr;

        // 2. Fulfill `ext_image_copy_capture_frame_v1` requests (blank black if locked).
        let mut remaining_ext = Vec::new();
        for item in self.screencast.pending_ext.drain(..) {
            let matches_output = match &item.source {
                CaptureSourceKind::Output(n) => n == &out_name,
                CaptureSourceKind::Toplevel(_) => true,
            };
            if item.ready_to_capture && item.buffer.is_some() && matches_output {
                let is_stopped = self
                    .screencast
                    .ext_sessions
                    .get(&item.session_id)
                    .is_none_or(|s| s.stopped);
                if is_stopped {
                    item.frame.failed(FailureReason::Stopped);
                    continue;
                }
                if let Some(buf) = &item.buffer {
                    if let Some((cw, ch)) =
                        copy_to_wl_shm_buffer(buf, src_rgba, src_w, src_h, None, blank_black)
                    {
                        item.frame
                            .transform(smithay::reexports::wayland_server::protocol::wl_output::Transform::Normal);
                        item.frame.damage(0, 0, cw as i32, ch as i32);
                        item.frame.presentation_time(sec_hi, sec_lo, nsec);
                        item.frame.ready();
                    } else {
                        item.frame.failed(FailureReason::BufferConstraints);
                    }
                }
            } else if item.frame.is_alive() {
                remaining_ext.push(item);
            }
        }
        self.screencast.pending_ext = remaining_ext;

        // 3. Push frames to active PipeWire ScreenCast streams (~30fps).
        let now = Instant::now();
        for stream in &mut self.screencast.pw_streams {
            if !(stream.target_output.is_empty() || stream.target_output == out_name) {
                continue;
            }
            if now.duration_since(stream.last_push) < Duration::from_millis(32) {
                continue;
            }
            stream.last_push = now;
            if let Ok(mut guard) = stream.latest_bgra.lock() {
                let sw = stream.width.min(src_w).max(1);
                let sh = stream.height.min(src_h).max(1);
                let stride = (sw as usize) * 4;
                let needed = stride * (sh as usize);
                if guard.2.len() != needed {
                    guard.2.resize(needed, 0);
                }
                guard.0 = sw;
                guard.1 = sh;
                swizzle_rgba_to_bgra(
                    src_rgba,
                    src_w,
                    src_h,
                    Some((0, 0, sw, sh)),
                    &mut guard.2,
                    stride,
                    blank_black,
                );
            }
            let _ = stream.pw_tx.send(PipeWireCmd::PushFrame);
        }
    }
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for RageState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for RageState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let init_frame = |state: &mut Self,
                          data_init: &mut DataInit<'_, Self>,
                          frame: New<ZwlrScreencopyFrameV1>,
                          output: WlOutput,
                          crop: Option<(i32, i32, i32, i32)>| {
            let id = NEXT_CAPTURE_ID.fetch_add(1, Ordering::Relaxed);
            let frame_res = data_init.init(frame, id);
            let Some(out) = Output::from_resource(&output) else {
                frame_res.failed();
                return;
            };
            let phys = out
                .current_mode()
                .map(|m| m.size)
                .unwrap_or_else(|| (1280, 800).into());
            let (out_w, out_h) = (phys.w.max(1) as u32, phys.h.max(1) as u32);
            let resolved_crop = crop.map(|(x, y, w, h)| {
                let sx = x.max(0) as u32;
                let sy = y.max(0) as u32;
                let sw = (w.max(1) as u32).min(out_w.saturating_sub(sx)).max(1);
                let sh = (h.max(1) as u32).min(out_h.saturating_sub(sy)).max(1);
                (sx, sy, sw, sh)
            });
            let (bw, bh) = resolved_crop.map_or((out_w, out_h), |(_, _, cw, ch)| (cw, ch));
            frame_res.buffer(wl_shm::Format::Argb8888, bw, bh, bw * 4);
            if frame_res.version() >= 3 {
                frame_res.buffer_done();
            }
            state.screencast.pending_wlr.push(PendingWlrFrame {
                frame: frame_res,
                output_name: out.name(),
                width: bw,
                height: bh,
                crop: resolved_crop,
                buffer: None,
            });
        };

        match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput {
                frame,
                overlay_cursor: _,
                output,
            } => init_frame(state, data_init, frame, output, None),
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion {
                frame,
                overlay_cursor: _,
                output,
                x,
                y,
                width,
                height,
            } => init_frame(state, data_init, frame, output, Some((x, y, width, height))),
            zwlr_screencopy_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, u64> for RageState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        _data: &u64,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer }
            | zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => {
                if let Some(p) = state
                    .screencast
                    .pending_wlr
                    .iter_mut()
                    .find(|p| &p.frame == resource)
                {
                    let valid = p.width > 0 && p.height > 0;
                    if valid {
                        p.buffer = Some(buffer);
                        state.surface_committed = true;
                    } else {
                        resource.failed();
                    }
                }
            }
            zwlr_screencopy_frame_v1::Request::Destroy => {
                state
                    .screencast
                    .pending_wlr
                    .retain(|p| &p.frame != resource);
            }
            _ => {}
        }
    }
}

impl GlobalDispatch<ExtOutputImageCaptureSourceManagerV1, ()> for RageState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ExtOutputImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for RageState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtOutputImageCaptureSourceManagerV1,
        request: ext_output_image_capture_source_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_output_image_capture_source_manager_v1::Request::CreateSource { source, output } =
            request
        {
            let name = Output::from_resource(&output)
                .map(|o| o.name())
                .unwrap_or_default();
            data_init.init(source, CaptureSourceKind::Output(name));
        }
    }
}

impl GlobalDispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for RageState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ExtForeignToplevelImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for RageState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ExtForeignToplevelImageCaptureSourceManagerV1,
        request: ext_foreign_toplevel_image_capture_source_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_foreign_toplevel_image_capture_source_manager_v1::Request::CreateSource {
            source,
            toplevel_handle,
        } = request
        {
            let ident = ForeignToplevelHandle::from_resource(&toplevel_handle)
                .and_then(|h| {
                    state
                        .space
                        .elements()
                        .find(|w| {
                            window_key(w).is_some_and(|k| {
                                state
                                    .foreign_toplevel_handles
                                    .get(&k)
                                    .is_some_and(|(fh, _, _)| fh.identifier() == h.identifier())
                            })
                        })
                        .and_then(|w| state.output_for_window(w))
                        .map(|o| o.name())
                })
                .unwrap_or_default();
            data_init.init(source, CaptureSourceKind::Toplevel(ident));
        }
    }
}

impl Dispatch<ExtImageCaptureSourceV1, CaptureSourceKind> for RageState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtImageCaptureSourceV1,
        _request: ext_image_capture_source_v1::Request,
        _data: &CaptureSourceKind,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<ExtImageCopyCaptureManagerV1, ()> for RageState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ExtImageCopyCaptureManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for RageState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ExtImageCopyCaptureManagerV1,
        request: ext_image_copy_capture_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_manager_v1::Request::CreateSession {
                session,
                source,
                options: _,
            } => {
                let kind = source
                    .data::<CaptureSourceKind>()
                    .cloned()
                    .unwrap_or_else(|| CaptureSourceKind::Output(String::new()));
                let sid = NEXT_CAPTURE_ID.fetch_add(1, Ordering::Relaxed);
                let out_name = match &kind {
                    CaptureSourceKind::Output(n) | CaptureSourceKind::Toplevel(n) => n.clone(),
                };
                let (w, h) = state
                    .space
                    .outputs()
                    .find(|o| out_name.is_empty() || o.name() == out_name)
                    .and_then(|o| o.current_mode().map(|m| (m.size.w.max(1) as u32, m.size.h.max(1) as u32)))
                    .unwrap_or_else(|| {
                        (
                            state.shell.output_size.w.max(1) as u32,
                            state.shell.output_size.h.max(1) as u32,
                        )
                    });
                let sess = data_init.init(session, sid);
                sess.buffer_size(w, h);
                sess.shm_format(wl_shm::Format::Argb8888);
                sess.done();
                state.screencast.ext_sessions.insert(
                    sid,
                    ExtSessionEntry {
                        session: sess,
                        source: kind,
                        stopped: false,
                    },
                );
            }
            ext_image_copy_capture_manager_v1::Request::CreatePointerCursorSession {
                session,
                source: _,
                pointer: _,
            } => {
                let _cur = data_init.init(session, ());
            }
            ext_image_copy_capture_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, ()> for RageState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtImageCopyCaptureCursorSessionV1,
        request: ext_image_copy_capture_cursor_session_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_image_copy_capture_cursor_session_v1::Request::GetCaptureSession { session } =
            request
        {
            let sid = NEXT_CAPTURE_ID.fetch_add(1, Ordering::Relaxed);
            let sess = data_init.init(session, sid);
            sess.stopped();
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, u64> for RageState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ExtImageCopyCaptureSessionV1,
        request: ext_image_copy_capture_session_v1::Request,
        session_id: &u64,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_session_v1::Request::CreateFrame { frame } => {
                let fid = NEXT_CAPTURE_ID.fetch_add(1, Ordering::Relaxed);
                let frame_res = data_init.init(frame, fid);
                if let Some(sess) = state.screencast.ext_sessions.get(session_id) {
                    if sess.stopped {
                        frame_res.failed(FailureReason::Stopped);
                        return;
                    }
                    state.screencast.pending_ext.push(PendingExtFrame {
                        session_id: *session_id,
                        frame: frame_res,
                        source: sess.source.clone(),
                        buffer: None,
                        ready_to_capture: false,
                    });
                } else {
                    frame_res.failed(FailureReason::Stopped);
                }
            }
            ext_image_copy_capture_session_v1::Request::Destroy => {
                if let Some(entry) = state.screencast.ext_sessions.remove(session_id) {
                    let _ = entry.session;
                }
                state
                    .screencast
                    .pending_ext
                    .retain(|p| p.session_id != *session_id);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, u64> for RageState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureFrameV1,
        request: ext_image_copy_capture_frame_v1::Request,
        _frame_id: &u64,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_frame_v1::Request::AttachBuffer { buffer } => {
                if let Some(p) = state
                    .screencast
                    .pending_ext
                    .iter_mut()
                    .find(|p| &p.frame == resource)
                {
                    p.buffer = Some(buffer);
                }
            }
            ext_image_copy_capture_frame_v1::Request::DamageBuffer { .. } => {}
            ext_image_copy_capture_frame_v1::Request::Capture => {
                if let Some(p) = state
                    .screencast
                    .pending_ext
                    .iter_mut()
                    .find(|p| &p.frame == resource)
                {
                    if p.buffer.is_none() {
                        resource.failed(FailureReason::BufferConstraints);
                    } else {
                        p.ready_to_capture = true;
                        state.surface_committed = true;
                    }
                }
            }
            ext_image_copy_capture_frame_v1::Request::Destroy => {
                state
                    .screencast
                    .pending_ext
                    .retain(|p| &p.frame != resource);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swizzle_rgba_to_bgra_crops_and_blanks_black_when_locked() {
        // 2x2 RGBA pixels: (R=10, G=20, B=30, A=255), ...
        let src = [
            10u8, 20, 30, 255, 40, 50, 60, 255, //
            70, 80, 90, 255, 100, 110, 120, 255,
        ];
        let mut dst = vec![0u8; 2 * 2 * 4];
        let (cw, ch) = swizzle_rgba_to_bgra(&src, 2, 2, None, &mut dst, 8, false);
        assert_eq!((cw, ch), (2, 2));
        // BGRA byte order at (0,0): [30, 20, 10, 255]
        assert_eq!(&dst[0..4], &[30, 20, 10, 255]);
        assert_eq!(&dst[12..16], &[120, 110, 100, 255]);

        // Locked session writes opaque black instead of user pixels.
        swizzle_rgba_to_bgra(&src, 2, 2, None, &mut dst, 8, true);
        assert_eq!(&dst[0..4], &[0, 0, 0, 255]);
        assert_eq!(&dst[12..16], &[0, 0, 0, 255]);
    }
}
