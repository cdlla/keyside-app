//! Sound for the WebRTC branch: which audio devices to use, whether the Opus plugins are there, the playback
//! bin, and which part of the pipeline a bus error came from.

use anyhow::{Context, Result};
use gst::prelude::*;

/// The sound output and microphone elements, by factory name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioIo {
    pub sink: String,
    pub mic: String,
}

impl Default for AudioIo {
    /// The system's default speaker and microphone (the app).
    fn default() -> Self {
        AudioIo { sink: "autoaudiosink".into(), mic: "autoaudiosrc".into() }
    }
}

impl AudioIo {
    /// No real device: sound goes to a `fakesink`, the microphone is an `audiotestsrc` (made live where the mic
    /// bin is built).
    pub fn for_tests() -> AudioIo {
        AudioIo { sink: "fakesink".into(), mic: "audiotestsrc".into() }
    }
}

/// The playback bin's name; bus errors from inside it are sound faults.
pub const OUT_BIN: &str = "pikvm-audio-out";
/// The microphone bin's name; bus errors from inside it are microphone faults.
pub const MIC_BIN: &str = "pikvm-mic";

/// The playback bin's `volume` element.
pub(crate) const VOLUME: &str = "vol";
/// The playback bin's sink element.
pub(crate) const AUDIO_SINK: &str = "audio-sink";

/// Whether this GStreamer install can play the device's sound and send the microphone (Opus over RTP).
pub fn audio_support() -> bool {
    ["rtpopusdepay", "opusdec", "opusenc", "rtpopuspay", "audioconvert", "audioresample", "volume"]
        .iter()
        .all(|n| gst::ElementFactory::find(n).is_some())
}

/// What went wrong in the pipeline, by the part it happened in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PipelineFault {
    Video(String),
    AudioOut(String),
    Mic(String),
}

/// Classifies an error with text `text` from the element at `src_path` (`gst::Object::path_string`).
pub fn fault_of(src_path: &str, text: String) -> PipelineFault {
    if src_path.contains(&format!("/GstBin:{OUT_BIN}")) {
        PipelineFault::AudioOut(text)
    } else if src_path.contains(&format!("/GstBin:{MIC_BIN}")) {
        PipelineFault::Mic(text)
    } else {
        PipelineFault::Video(text)
    }
}

/// The playback bin [`OUT_BIN`]: `rtpopusdepay ! opusdec ! audioconvert ! audioresample ! volume ! <io.sink>`,
/// with a ghost `sink` pad for the RTP. The volume ([`VOLUME`]) starts muted when `muted`; the sink is
/// [`AUDIO_SINK`].
pub(crate) fn output_bin(io: &AudioIo, muted: bool) -> Result<gst::Bin> {
    let make = |factory: &str| {
        gst::ElementFactory::make(factory).build().with_context(|| format!("needs GStreamer element {factory}"))
    };
    let vol = gst::ElementFactory::make("volume").name(VOLUME).property("mute", muted).build();
    let vol = vol.context("needs GStreamer element volume")?;
    let sink = gst::ElementFactory::make(&io.sink).name(AUDIO_SINK).build();
    let sink = sink.with_context(|| format!("needs GStreamer element {}", io.sink))?;
    if io.sink == "fakesink" {
        // Tests only: nothing to keep in time with. Real sinks keep `sync=true` (no underruns).
        sink.set_property("sync", false);
    }
    no_preroll(&sink);
    let elements = [make("rtpopusdepay")?, make("opusdec")?, make("audioconvert")?, make("audioresample")?, vol, sink];
    let bin = gst::Bin::with_name(OUT_BIN);
    bin.add_many(&elements)?;
    gst::Element::link_many(&elements)?;
    let pad = elements[0].static_pad("sink").context("rtpopusdepay has no sink pad")?;
    bin.add_pad(&gst::GhostPad::builder_with_target(&pad)?.name("sink").build())?;
    Ok(bin)
}

/// Keeps `sink`, added to a playing pipeline, from prerolling. A sink that prerolls takes the whole pipeline, picture
/// and all, back to PAUSED until it has data, and a leg that ended meanwhile could hang: its threads waited for sinks
/// that were waiting for the pipeline, which was waiting for the leg's elements. `sink` may be a bin, as `autoaudiosink`
/// is.
fn no_preroll(sink: &gst::Element) {
    fn set(e: &gst::Element) {
        if e.find_property("async").is_some() {
            e.set_property("async", false);
        }
    }
    set(sink);
    if let Some(bin) = sink.downcast_ref::<gst::Bin>() {
        bin.connect_deep_element_added(|_, _, e| set(e));
        bin.iterate_recurse().into_iter().flatten().for_each(|e| set(&e));
    }
}

/// The microphone bin [`MIC_BIN`]: `<io.mic> ! audioconvert ! audioresample ! audio/x-raw,rate=48000,channels=1 !
/// opusenc ! rtpopuspay ! application/x-rtp` (mono Opus at 64 kbit/s in 20 ms voice frames, payload type `pt`),
/// with a ghost `src` pad for the RTP. A test tone (`audiotestsrc`) is made live, as a microphone is.
pub(crate) fn mic_bin(io: &AudioIo, pt: u8) -> Result<gst::Bin> {
    let make = |factory: &str| {
        gst::ElementFactory::make(factory).build().with_context(|| format!("needs GStreamer element {factory}"))
    };
    let src = make(&io.mic)?;
    if io.mic == "audiotestsrc" {
        src.set_property("is-live", true);
    }
    let raw = gst::Caps::builder("audio/x-raw").field("rate", 48000i32).field("channels", 1i32).build();
    let raw = gst::ElementFactory::make("capsfilter").property("caps", raw).build()?;
    let enc = make("opusenc")?;
    enc.set_property("bitrate", 64000i32);
    enc.set_property_from_str("frame-size", "20");
    enc.set_property_from_str("audio-type", "voice");
    let pay = make("rtpopuspay")?;
    pay.set_property("pt", u32::from(pt));
    let rtp = gst::Caps::builder("application/x-rtp")
        .field("media", "audio")
        .field("encoding-name", "OPUS")
        .field("clock-rate", 48000i32)
        .field("payload", i32::from(pt))
        .build();
    let rtp = gst::ElementFactory::make("capsfilter").property("caps", rtp).build()?;
    let elements = [src, make("audioconvert")?, make("audioresample")?, raw, enc, pay, rtp];
    let bin = gst::Bin::with_name(MIC_BIN);
    bin.add_many(&elements)?;
    gst::Element::link_many(&elements)?;
    let pad = elements[6].static_pad("src").context("capsfilter has no src pad")?;
    bin.add_pad(&gst::GhostPad::builder_with_target(&pad)?.name("src").build())?;
    Ok(bin)
}

/// Stops the microphone bin `mic` while the `webrtcbin` it feeds still runs. A buffer on its way through `webrtcbin`
/// can be held up in there; the flush makes it return, so that the bin can stop.
pub(crate) fn stop_mic(mic: &gst::Element) {
    if let Some(src) = mic.static_pad("src") {
        src.push_event(gst::event::FlushStart::new());
    }
    let _ = mic.set_state(gst::State::Null);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use fake_kvmd::skip::{Need, skip};

    use super::*;

    #[test]
    fn test_io_uses_no_real_device() {
        let io = AudioIo::for_tests();
        assert_eq!(io, AudioIo { sink: "fakesink".into(), mic: "audiotestsrc".into() });
        for name in [&io.sink, &io.mic] {
            for device in ["auto", "osx", "pulse", "alsa", "pipewire"] {
                assert!(!name.contains(device), "{name} looks like a real device ({device})");
            }
        }
    }

    #[test]
    fn fault_of_names_the_bin() {
        let t = || "boom".to_owned();
        assert_eq!(
            fault_of("/GstPipeline:pipeline0/GstBin:pikvm-audio-out/GstAutoAudioSink:autoaudiosink0", t()),
            PipelineFault::AudioOut(t())
        );
        assert_eq!(fault_of("/GstPipeline:pipeline0/GstBin:pikvm-mic/GstAudioTestSrc:x", t()), PipelineFault::Mic(t()));
        assert_eq!(fault_of("/GstPipeline:pipeline0/GstH264Parse:h264parse0", t()), PipelineFault::Video(t()));
        assert_eq!(fault_of("", t()), PipelineFault::Video(t()));
    }

    /// GStreamer is initialised and has the Opus plugins; otherwise the test is skipped (or fails when required).
    fn opus_ready(test: &str) -> bool {
        gst::init().unwrap();
        if !audio_support() {
            skip(test, Need::GstElements, "GStreamer Opus plugins are missing");
            return false;
        }
        true
    }

    #[test]
    fn output_bin_has_named_elements() {
        if !opus_ready("output_bin_has_named_elements") {
            return;
        }
        for muted in [false, true] {
            let bin = output_bin(&AudioIo::for_tests(), muted).unwrap();
            assert_eq!(bin.name(), OUT_BIN);
            let vol = bin.by_name(VOLUME).expect("a volume element");
            assert_eq!(vol.factory().unwrap().name(), "volume");
            assert_eq!(vol.property::<bool>("mute"), muted);
            let sink = bin.by_name(AUDIO_SINK).expect("a sink element");
            assert_eq!(sink.factory().unwrap().name(), "fakesink");
            assert!(!sink.property::<bool>("sync"), "the test sink doesn't sync");
            assert!(!sink.property::<bool>("async"), "the sink doesn't preroll");
            assert!(bin.static_pad("sink").is_some(), "a ghost sink pad");
        }
    }

    /// `autoaudiosink` is a bin that picks its real sink when it starts.
    #[test]
    fn no_preroll_reaches_the_sinks_inside_a_bin() {
        gst::init().unwrap();
        let sink = || gst::ElementFactory::make("fakesink").build().unwrap();
        let (bin, early, late) = (gst::Bin::new(), sink(), sink());
        bin.add(&early).unwrap();
        no_preroll(bin.upcast_ref());
        bin.add(&late).unwrap();
        assert!(!early.property::<bool>("async") && !late.property::<bool>("async"));
    }

    #[test]
    fn mic_bin_sends_mono_opus_with_the_offer_pt() {
        if !opus_ready("mic_bin_sends_mono_opus_with_the_offer_pt") {
            return;
        }
        let bin = mic_bin(&AudioIo::for_tests(), 109).unwrap();
        assert_eq!(bin.name(), MIC_BIN);
        let by_factory = |f: &str| {
            bin.iterate_elements()
                .into_iter()
                .flatten()
                .find(|e| e.factory().is_some_and(|x| x.name() == f))
                .unwrap_or_else(|| panic!("no {f}"))
        };
        assert!(by_factory("audiotestsrc").property::<bool>("is-live"), "the test tone is live");
        let enc = by_factory("opusenc");
        assert_eq!(enc.property::<i32>("bitrate"), 64000);
        assert_eq!(enc.property_value("frame-size").serialize().unwrap().as_str(), "20");
        assert_eq!(enc.property_value("audio-type").serialize().unwrap().as_str(), "voice");
        assert_eq!(by_factory("rtpopuspay").property::<u32>("pt"), 109);

        // Runs without a peer: the RTP leaving the ghost pad is mono 48 kHz Opus with payload type 109.
        let pipeline = gst::Pipeline::new();
        let sink = gst::ElementFactory::make("fakesink").property("sync", false).build().unwrap();
        pipeline.add(&bin).unwrap();
        pipeline.add(&sink).unwrap();
        bin.link(&sink).unwrap();
        let pad = sink.static_pad("sink").unwrap();
        let buffers = Arc::new(AtomicUsize::new(0));
        let count = buffers.clone();
        pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            gst::PadProbeReturn::Ok
        });
        pipeline.set_state(gst::State::Playing).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while buffers.load(Ordering::SeqCst) < 5 {
            assert!(Instant::now() < deadline, "only {} RTP buffers", buffers.load(Ordering::SeqCst));
            std::thread::sleep(Duration::from_millis(20));
        }
        let caps = pad.current_caps().expect("negotiated caps");
        let s = caps.structure(0).unwrap();
        assert_eq!(s.name(), "application/x-rtp");
        assert_eq!(s.get::<i32>("payload").unwrap(), 109);
        assert_eq!(s.get::<i32>("clock-rate").unwrap(), 48000);
        assert_eq!(s.get::<&str>("encoding-name").unwrap(), "OPUS");
        pipeline.set_state(gst::State::Null).unwrap();
    }

    /// The bin decodes Opus RTP to 48 kHz stereo and keeps flowing while muted (no WebRTC, no UDP, no device).
    #[test]
    fn output_bin_plays_opus_rtp() {
        if !opus_ready("output_bin_plays_opus_rtp") {
            return;
        }
        let pipeline = gst::Pipeline::new();
        let make = |n: &str| gst::ElementFactory::make(n).build().unwrap();
        let src = gst::ElementFactory::make("audiotestsrc").property("is-live", true).build().unwrap();
        let caps = gst::ElementFactory::make("capsfilter")
            .property("caps", gst::Caps::builder("audio/x-raw").field("rate", 48000i32).field("channels", 2i32).build())
            .build()
            .unwrap();
        let (enc, pay) = (make("opusenc"), make("rtpopuspay"));
        let bin = output_bin(&AudioIo::for_tests(), false).unwrap();
        pipeline.add_many([&src, &caps, &enc, &pay]).unwrap();
        pipeline.add(&bin).unwrap();
        gst::Element::link_many([&src, &caps, &enc, &pay]).unwrap();
        pay.link(&bin).unwrap();

        let sink_pad = bin.by_name(AUDIO_SINK).unwrap().static_pad("sink").unwrap();
        let buffers = Arc::new(AtomicUsize::new(0));
        let count = buffers.clone();
        sink_pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            gst::PadProbeReturn::Ok
        });
        pipeline.set_state(gst::State::Playing).unwrap();
        let wait_for = |n: usize| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while buffers.load(Ordering::SeqCst) < n {
                assert!(Instant::now() < deadline, "only {} buffers reached the sink", buffers.load(Ordering::SeqCst));
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait_for(10);
        let caps = sink_pad.current_caps().expect("negotiated caps");
        let s = caps.structure(0).unwrap();
        assert_eq!(s.get::<i32>("rate").unwrap(), 48000);
        assert_eq!(s.get::<i32>("channels").unwrap(), 2);

        bin.by_name(VOLUME).unwrap().set_property("mute", true);
        let seen = buffers.load(Ordering::SeqCst);
        wait_for(seen + 10);
        pipeline.set_state(gst::State::Null).unwrap();
    }
}
