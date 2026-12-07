//! GStreamer H.264 pipeline: appsrc -> h264parse -> decoder -> sink.

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use gst::prelude::*;
use gtk::gdk;
use tracing::{debug, error, info, warn};

/// Decoders in order of preference (hardware first).
pub const DECODER_PREFERENCE: [&str; 5] = ["vah264dec", "vtdec_hw", "vtdec", "avdec_h264", "openh264dec"];

/// Initialises GStreamer and registers the statically linked `gtk4paintablesink` plugin.
pub fn init() -> Result<()> {
    gst::init()?;
    gstgtk4::plugin_register_static().context("registering gtk4paintablesink")?;
    Ok(())
}

/// Picks the decoder: the override if available, otherwise the first available preferred one.
pub fn pick_decoder(override_name: Option<&str>, is_available: impl Fn(&str) -> bool) -> Option<String> {
    if let Some(name) = override_name {
        if is_available(name) {
            return Some(name.to_owned());
        }
        warn!("requested decoder {name} is not available, falling back");
    }
    DECODER_PREFERENCE.iter().find(|d| is_available(d)).map(|d| (*d).to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkMode {
    Gl,
    Cpu,
}

impl SinkMode {
    /// Reads `PIKVM_VIEWER_SINK=gl|cpu`.
    pub fn from_env() -> Option<SinkMode> {
        match std::env::var("PIKVM_VIEWER_SINK").ok()?.to_ascii_lowercase().as_str() {
            "gl" => Some(SinkMode::Gl),
            "cpu" => Some(SinkMode::Cpu),
            other => {
                warn!("ignoring unknown PIKVM_VIEWER_SINK={other}");
                None
            }
        }
    }
}

pub struct VideoPipeline {
    pipeline: gst::Pipeline,
    appsrc: gst_app::AppSrc,
    decoder: String,
    sink_mode: Option<SinkMode>,
}

/// Cheap, cloneable handle used to feed access units into the pipeline.
#[derive(Clone)]
pub struct FramePusher {
    appsrc: gst_app::AppSrc,
}

impl FramePusher {
    pub fn push(&self, key: bool, data: bytes::Bytes) {
        self.push_buffer(key, data, None);
    }

    /// Like `push`, with an explicit presentation time (the appsrc only stamps buffers that have none).
    pub fn push_at(&self, key: bool, data: bytes::Bytes, pts: Duration) {
        self.push_buffer(key, data, Some(gst::ClockTime::from_nseconds(pts.as_nanos() as u64)));
    }

    fn push_buffer(&self, key: bool, data: bytes::Bytes, pts: Option<gst::ClockTime>) {
        let mut buffer = gst::Buffer::from_slice(data);
        if let Some(pts) = pts {
            buffer.get_mut().expect("fresh buffer is writable").set_pts(pts);
        }
        if !key {
            buffer.get_mut().expect("fresh buffer is writable").set_flags(gst::BufferFlags::DELTA_UNIT);
        }
        match self.appsrc.push_buffer(buffer) {
            Ok(_) | Err(gst::FlowError::Flushing) => {}
            Err(e) => warn!("push_buffer failed: {e:?}"),
        }
    }
}

impl VideoPipeline {
    /// Builds a pipeline ending in `gtk4paintablesink`. Call on the main thread after GTK init.
    pub fn new_gtk(decoder_override: Option<&str>, sink_mode: Option<SinkMode>) -> Result<(Self, gdk::Paintable)> {
        let gtk_sink = gst::ElementFactory::make("gtk4paintablesink").build().context("gtk4paintablesink missing")?;
        let paintable = gtk_sink.property::<gdk::Paintable>("paintable");
        let has_gl = paintable.property::<Option<gdk::GLContext>>("gl-context").is_some();
        let mode = match (sink_mode, has_gl) {
            (Some(SinkMode::Cpu), _) => SinkMode::Cpu,
            (Some(SinkMode::Gl), false) => {
                warn!("GL sink requested but no GL context is available, using the CPU sink");
                SinkMode::Cpu
            }
            (_, true) => SinkMode::Gl,
            (_, false) => SinkMode::Cpu,
        };
        let sink: gst::Element = match mode {
            SinkMode::Gl => {
                let bin = gst::ElementFactory::make("glsinkbin").property("sink", &gtk_sink).build()?;
                bin.set_property("sync", false);
                bin
            }
            SinkMode::Cpu => {
                let bin = gst::Bin::new();
                let convert = gst::ElementFactory::make("videoconvert").build()?;
                gtk_sink.set_property("sync", false);
                bin.add_many([&convert, &gtk_sink])?;
                convert.link(&gtk_sink)?;
                let pad = convert.static_pad("sink").ok_or_else(|| anyhow!("videoconvert has no sink pad"))?;
                bin.add_pad(&gst::GhostPad::with_target(&pad)?)?;
                bin.upcast()
            }
        };
        let mut p = Self::build(decoder_override, sink)?;
        p.sink_mode = Some(mode);
        Ok((p, paintable))
    }

    /// Builds a pipeline ending in an arbitrary sink (used headless in tests).
    pub fn new_with_sink(decoder_override: Option<&str>, sink: gst::Element) -> Result<Self> {
        Self::build(decoder_override, sink)
    }

    fn build(decoder_override: Option<&str>, sink: gst::Element) -> Result<Self> {
        let decoder = pick_decoder(decoder_override, |n| gst::ElementFactory::find(n).is_some())
            .ok_or_else(|| anyhow!("no H.264 decoder available"))?;
        info!("using decoder {decoder}");
        let caps =
            gst::Caps::builder("video/x-h264").field("stream-format", "byte-stream").field("alignment", "au").build();
        let appsrc =
            gst_app::AppSrc::builder().is_live(true).do_timestamp(true).format(gst::Format::Time).caps(&caps).build();
        let parse = gst::ElementFactory::make("h264parse").build()?;
        let dec = gst::ElementFactory::make(&decoder).build()?;
        let pipeline = gst::Pipeline::new();
        pipeline.add_many([appsrc.upcast_ref(), &parse, &dec, &sink])?;
        gst::Element::link_many([appsrc.upcast_ref(), &parse, &dec, &sink])?;
        Ok(Self { pipeline, appsrc, decoder, sink_mode: None })
    }

    pub fn decoder_name(&self) -> &str {
        &self.decoder
    }

    pub fn sink_mode(&self) -> Option<SinkMode> {
        self.sink_mode
    }

    pub fn play(&self) -> Result<()> {
        self.pipeline.set_state(gst::State::Playing).context("set Playing")?;
        Ok(())
    }

    pub fn stop(&self) {
        if let Err(e) = self.pipeline.set_state(gst::State::Null) {
            error!("failed to stop pipeline: {e}");
        }
    }

    pub fn end_of_stream(&self) {
        if let Err(e) = self.appsrc.end_of_stream() {
            debug!("end_of_stream failed: {e:?}");
        }
    }

    pub fn bus(&self) -> gst::Bus {
        self.pipeline.bus().expect("pipeline has a bus")
    }

    /// Calls `f` with the error text of every `ERROR` bus message (from a streaming thread).
    pub fn on_error(&self, f: impl Fn(String) + Send + Sync + 'static) {
        self.bus().set_sync_handler(move |_, msg| {
            if let gst::MessageView::Error(e) = msg.view() {
                error!("pipeline error: {} ({:?})", e.error(), e.debug());
                f(e.error().to_string());
            }
            gst::BusSyncReply::Pass
        });
    }

    pub fn frame_pusher(&self) -> FramePusher {
        FramePusher { appsrc: self.appsrc.clone() }
    }
}

impl Drop for VideoPipeline {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}
