use std::sync::{Arc, Mutex};
use std::time::Duration;

use fake_kvmd::annexb::split_access_units;
use gst::prelude::*;
use keyside::video::*;
use kvmd_client::session::LegId;
use kvmd_client::stream::StreamKind;

fn avail<'a>(names: &'a [&'a str]) -> impl Fn(&str) -> bool + 'a {
    move |n| names.contains(&n)
}

#[test]
fn prefers_hardware() {
    assert_eq!(pick_decoder(None, avail(&["openh264dec", "vah264dec"])).as_deref(), Some("vah264dec"));
}
#[test]
fn falls_back_to_software() {
    assert_eq!(pick_decoder(None, avail(&["openh264dec"])).as_deref(), Some("openh264dec"));
}
#[test]
fn honours_available_override() {
    assert_eq!(pick_decoder(Some("openh264dec"), avail(&["vah264dec", "openh264dec"])).as_deref(), Some("openh264dec"));
}
#[test]
fn ignores_unavailable_override() {
    assert_eq!(pick_decoder(Some("nosuchdec"), avail(&["openh264dec"])).as_deref(), Some("openh264dec"));
}
#[test]
fn none_when_nothing_available() {
    assert_eq!(pick_decoder(None, avail(&[])), None);
}

/// Pushes the clips through the decoder into an appsink; returns (frame count, distinct sizes).
type Sizes = Vec<(i32, i32)>;

fn decode(decoder: &str, clips: &[&str]) -> (usize, Sizes) {
    let sink = gst_app::AppSink::builder().caps(&gst::Caps::builder("video/x-raw").build()).sync(false).build();
    let state: Arc<Mutex<(usize, Sizes)>> = Arc::default();
    let st = state.clone();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |s| {
                let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let info = gst_video::VideoInfo::from_caps(sample.caps().unwrap()).unwrap();
                let size = (info.width() as i32, info.height() as i32);
                let mut st = st.lock().unwrap();
                st.0 += 1;
                if st.1.last() != Some(&size) {
                    st.1.push(size);
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    let p = VideoPipeline::new_with_sink(Some(decoder), sink.upcast()).unwrap();
    assert_eq!(p.decoder_name(), decoder);
    let pusher = p.frame_pusher();
    p.play().unwrap();
    // Explicit 30 fps timestamps: the live appsrc would otherwise stamp the frames with arrival times.
    let mut n = 0u64;
    for clip in clips {
        let data = std::fs::read(fake_kvmd::testdata(clip)).unwrap();
        for au in split_access_units(&data) {
            pusher.push_at(au.key, au.data, Duration::from_millis(n * 33));
            n += 1;
            // Not in one go: what is too far behind is skipped.
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    p.end_of_stream();
    let msg = p
        .bus()
        .timed_pop_filtered(gst::ClockTime::from_seconds(10), &[gst::MessageType::Eos, gst::MessageType::Error])
        .unwrap_or_else(|| panic!("timeout waiting for EOS with {decoder}"));
    if let gst::MessageView::Error(e) = msg.view() {
        panic!("decoder {decoder} error: {} ({:?})", e.error(), e.debug());
    }
    p.stop();
    std::thread::sleep(Duration::from_millis(10));
    let st = state.lock().unwrap();
    (st.0, st.1.clone())
}

/// Checks a decode result. Software decoders output every frame; a hardware decoder (VideoToolbox under load
/// in particular) may drop one, which the viewer tolerates, so one missing frame is accepted there.
fn assert_decoded(decoder: &str, (frames, sizes): (usize, Sizes), want_frames: usize, want_sizes: Sizes) {
    assert_eq!(sizes, want_sizes, "decoder {decoder}");
    let hardware = matches!(decoder, "vah264dec" | "vtdec_hw" | "vtdec");
    let min = if hardware { want_frames - 1 } else { want_frames };
    assert!((min..=want_frames).contains(&frames), "decoder {decoder}: {frames} of {want_frames} frames");
}

#[test]
fn decodes_test_clip_headless() {
    init().unwrap();
    for d in DECODER_PREFERENCE.iter().filter(|d| gst::ElementFactory::find(d).is_some()) {
        assert_decoded(d, decode(d, &["clip-240p.h264"]), 60, vec![(320, 240)]);
    }
}
#[test]
fn decoders_survive_resolution_change() {
    init().unwrap();
    for d in DECODER_PREFERENCE.iter().filter(|d| gst::ElementFactory::find(d).is_some()) {
        assert_decoded(d, decode(d, &["clip-240p.h264", "clip-360p.h264"]), 90, vec![(320, 240), (480, 360)]);
    }
}

/// A headless pipeline whose appsink records the size of every decoded frame.
fn headless() -> (VideoPipeline, Arc<Mutex<Sizes>>) {
    let sink = gst_app::AppSink::builder().caps(&gst::Caps::builder("video/x-raw").build()).sync(false).build();
    let sizes: Arc<Mutex<Sizes>> = Arc::default();
    let st = sizes.clone();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |s| {
                let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let info = gst_video::VideoInfo::from_caps(sample.caps().unwrap()).unwrap();
                st.lock().unwrap().push((info.width() as i32, info.height() as i32));
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    let p = VideoPipeline::new_with_sink(None, sink.upcast()).unwrap();
    p.play().unwrap();
    (p, sizes)
}

fn wait_for(what: &str, cond: impl Fn() -> bool) {
    let start = std::time::Instant::now();
    while !cond() {
        assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn push_jpegs(pusher: &FramePusher, n: usize) {
    for i in 0..n {
        let data = std::fs::read(fake_kvmd::testdata(&format!("mjpeg/frame-{i:02}.jpg"))).unwrap();
        pusher.push_jpeg(data.into());
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn push_clip(pusher: &FramePusher, clip: &str) {
    let data = std::fs::read(fake_kvmd::testdata(clip)).unwrap();
    for (n, au) in split_access_units(&data).into_iter().enumerate() {
        pusher.push_at(au.key, au.data, Duration::from_millis(n as u64 * 33));
    }
}

fn count(sizes: &Arc<Mutex<Sizes>>, size: (i32, i32)) -> usize {
    sizes.lock().unwrap().iter().filter(|s| **s == size).count()
}

#[test]
fn mjpeg_branch_decodes() {
    init().unwrap();
    let (p, sizes) = headless();
    p.set_branch(StreamKind::Mjpeg, LegId::for_test(1)).unwrap();
    push_jpegs(&p.frame_pusher(), 5);
    wait_for("3 decoded JPEGs", || count(&sizes, (320, 240)) >= 3);
    p.stop();
}

#[test]
fn switch_branch_changes_size_on_same_sink() {
    init().unwrap();
    let (p, sizes) = headless();
    let pusher = p.frame_pusher();
    p.set_branch(StreamKind::Direct, LegId::for_test(1)).unwrap();
    push_clip(&pusher, "clip-360p.h264");
    wait_for("360p frames", || count(&sizes, (480, 360)) >= 3);
    p.set_branch(StreamKind::Mjpeg, LegId::for_test(2)).unwrap();
    push_jpegs(&pusher, 5);
    wait_for("JPEG frames", || count(&sizes, (320, 240)) >= 3);
    p.stop();
}

#[test]
fn switch_back_to_direct_decodes() {
    init().unwrap();
    let (p, sizes) = headless();
    let pusher = p.frame_pusher();
    p.set_branch(StreamKind::Mjpeg, LegId::for_test(1)).unwrap();
    push_jpegs(&pusher, 3);
    wait_for("JPEG frames", || count(&sizes, (320, 240)) >= 1);
    p.set_branch(StreamKind::Direct, LegId::for_test(2)).unwrap();
    push_clip(&pusher, "clip-360p.h264");
    wait_for("360p frames", || count(&sizes, (480, 360)) >= 3);
    p.stop();
}

#[test]
fn frame_of_another_kind_switches_the_branch_first() {
    init().unwrap();
    let (p, sizes) = headless();
    let pusher = p.frame_pusher();
    p.set_branch(StreamKind::Direct, LegId::for_test(1)).unwrap();
    // No begin/set_branch for MJPEG: the first JPEG itself must switch, and not be lost.
    pusher.push_jpeg(std::fs::read(fake_kvmd::testdata("mjpeg/frame-00.jpg")).unwrap().into());
    wait_for("the first JPEG", || count(&sizes, (320, 240)) >= 1);
    p.stop();
}

#[test]
fn reporter_sees_buffers_tagged_with_their_own_leg() {
    init().unwrap();
    let (p, _sizes) = headless();
    let seen: Arc<Mutex<Vec<LegId>>> = Arc::default();
    let s = seen.clone();
    p.set_buffer_probe(move |leg| s.lock().unwrap().push(leg));
    let pusher = p.frame_pusher();
    p.set_branch(StreamKind::Mjpeg, LegId::for_test(1)).unwrap();
    push_jpegs(&pusher, 3);
    wait_for("reports", || !seen.lock().unwrap().is_empty());
    p.set_branch(StreamKind::Direct, LegId::for_test(2)).unwrap();
    // Everything reported so far, and by the old branch, is leg 1; leg 2 only after its own frames.
    assert!(seen.lock().unwrap().iter().all(|l| *l == LegId::for_test(1)));
    push_clip(&pusher, "clip-240p.h264");
    wait_for("leg 2 reports", || seen.lock().unwrap().contains(&LegId::for_test(2)));
    p.stop();
}

/// The frames a [`slow`] screen showed, as raw pixels.
type Shown = Arc<Mutex<Vec<Vec<u8>>>>;

/// A playing pipeline whose screen takes `each` per frame, as when the system slows down an app nobody sees.
fn slow(each: Duration) -> (VideoPipeline, Shown) {
    let sink = gst_app::AppSink::builder().caps(&gst::Caps::builder("video/x-raw").build()).sync(false).build();
    let shown = Shown::default();
    let st = shown.clone();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |s| {
                let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let pixels = sample.buffer().unwrap().map_readable().unwrap().to_vec();
                std::thread::sleep(each);
                st.lock().unwrap().push(pixels);
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    let p = VideoPipeline::new_with_sink(None, sink.upcast()).unwrap();
    p.play().unwrap();
    (p, shown)
}

/// Waits until no frame has been shown for half a second; returns how many were shown in all.
fn settle(shown: &Shown) -> usize {
    let mut last = (shown.lock().unwrap().len(), std::time::Instant::now());
    while last.1.elapsed() < Duration::from_millis(500) {
        std::thread::sleep(Duration::from_millis(10));
        let n = shown.lock().unwrap().len();
        if n != last.0 {
            last = (n, std::time::Instant::now());
        }
    }
    last.0
}

fn jpeg(i: usize) -> bytes::Bytes {
    std::fs::read(fake_kvmd::testdata(&format!("mjpeg/frame-{i:02}.jpg"))).unwrap().into()
}

#[test]
fn a_slow_screen_skips_to_the_newest_jpeg() {
    init().unwrap();
    // What the last frame looks like.
    let (p, shown) = slow(Duration::ZERO);
    p.set_branch(StreamKind::Mjpeg, LegId::for_test(1)).unwrap();
    p.frame_pusher().push_jpeg(jpeg(9));
    wait_for("a frame", || !shown.lock().unwrap().is_empty());
    let newest = shown.lock().unwrap()[0].clone();
    p.stop();

    let (p, shown) = slow(Duration::from_millis(50));
    p.set_branch(StreamKind::Mjpeg, LegId::for_test(1)).unwrap();
    let pusher = p.frame_pusher();
    for i in 0..200 {
        pusher.push_jpeg(jpeg(i % 9));
    }
    pusher.push_jpeg(jpeg(9));
    let n = settle(&shown);
    assert!(n <= 20, "{n} of 201 frames were shown: the old ones should have been skipped");
    assert!(shown.lock().unwrap().last() == Some(&newest), "the newest frame isn't the one left on the screen");
    p.stop();
}

#[test]
fn a_slow_screen_skips_to_a_newer_h264_keyframe() {
    init().unwrap();
    let (p, shown) = slow(Duration::from_millis(20));
    p.set_branch(StreamKind::Direct, LegId::for_test(1)).unwrap();
    let pusher = p.frame_pusher();
    let clip = split_access_units(&std::fs::read(fake_kvmd::testdata("clip-240p.h264")).unwrap());
    assert!(clip[0].key);
    for _ in 0..10 {
        for au in &clip {
            pusher.push(au.key, au.data.clone());
        }
    }
    let n = settle(&shown);
    assert!(n > 0 && n <= 120, "{n} of {} frames were shown: the old ones should have been skipped", 10 * clip.len());
    // What comes next is shown again, from its keyframe on.
    for au in &clip[..20] {
        pusher.push(au.key, au.data.clone());
        std::thread::sleep(Duration::from_millis(20));
    }
    let more = settle(&shown) - n;
    assert!(more >= 15, "{more} of 20 frames were shown afterwards");
    p.stop();
}

#[test]
fn a_slow_screen_asks_for_the_keyframe_it_waits_for() {
    init().unwrap();
    let (p, shown) = slow(Duration::from_millis(20));
    let asked: Arc<Mutex<Vec<LegId>>> = Arc::default();
    let a = asked.clone();
    p.set_behind_probe(move |leg| a.lock().unwrap().push(leg));
    let leg = LegId::for_test(7);
    p.set_branch(StreamKind::Direct, leg).unwrap();
    let pusher = p.frame_pusher();
    let clip = split_access_units(&std::fs::read(fake_kvmd::testdata("clip-240p.h264")).unwrap());
    let delta = clip.iter().find(|au| !au.key).unwrap();
    pusher.push(true, clip[0].data.clone());
    wait_for("a frame", || !shown.lock().unwrap().is_empty());
    assert!(asked.lock().unwrap().is_empty(), "nothing to ask for yet");
    // Much more than may wait, and then silence, as on a still screen.
    for _ in 0..200 {
        pusher.push(false, delta.data.clone());
    }
    settle(&shown);
    assert_eq!(*asked.lock().unwrap(), [leg], "asked once, when there was nothing left to show");
    // The keyframe it asked for.
    let before = shown.lock().unwrap().len();
    pusher.push(true, clip[0].data.clone());
    wait_for("the keyframe", || shown.lock().unwrap().len() > before);
    // Nothing more to ask for.
    pusher.push(false, delta.data.clone());
    settle(&shown);
    assert_eq!(asked.lock().unwrap().len(), 1);
    p.stop();
}

#[test]
fn local_support_reports_jpegdec() {
    init().unwrap();
    assert_eq!(local_support().mjpeg, gst::ElementFactory::find("jpegdec").is_some());
}

/// A "decoder" that refuses to leave NULL, counting how often it is created.
mod failing {
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gst::glib;
    use gst::prelude::*;
    use gst::subclass::prelude::*;

    pub static CREATED: AtomicUsize = AtomicUsize::new(0);

    mod imp {
        use super::*;

        #[derive(Default)]
        pub struct FailingDec;

        #[glib::object_subclass]
        impl ObjectSubclass for FailingDec {
            const NAME: &'static str = "PvTestFailingDec";
            type Type = super::FailingDec;
            type ParentType = gst::Element;
        }

        impl ObjectImpl for FailingDec {
            fn constructed(&self) {
                self.parent_constructed();
                CREATED.fetch_add(1, Ordering::SeqCst);
                let obj = self.obj();
                for t in obj.pad_template_list() {
                    obj.add_pad(&gst::Pad::from_template(&t)).unwrap();
                }
            }
        }

        impl GstObjectImpl for FailingDec {}

        impl ElementImpl for FailingDec {
            fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
                static META: LazyLock<gst::subclass::ElementMetadata> = LazyLock::new(|| {
                    gst::subclass::ElementMetadata::new("Failing decoder", "Codec/Decoder/Video", "Test", "test")
                });
                Some(&META)
            }

            fn pad_templates() -> &'static [gst::PadTemplate] {
                static T: LazyLock<Vec<gst::PadTemplate>> = LazyLock::new(|| {
                    let any = gst::Caps::new_any();
                    vec![
                        gst::PadTemplate::new("sink", gst::PadDirection::Sink, gst::PadPresence::Always, &any).unwrap(),
                        gst::PadTemplate::new("src", gst::PadDirection::Src, gst::PadPresence::Always, &any).unwrap(),
                    ]
                });
                T.as_ref()
            }

            fn change_state(&self, t: gst::StateChange) -> Result<gst::StateChangeSuccess, gst::StateChangeError> {
                if t == gst::StateChange::NullToReady {
                    return Err(gst::StateChangeError);
                }
                self.parent_change_state(t)
            }
        }
    }

    glib::wrapper! {
        pub struct FailingDec(ObjectSubclass<imp::FailingDec>) @extends gst::Element, gst::Object;
    }

    pub fn register() {
        gst::Element::register(None, "pvtestfailingdec", gst::Rank::NONE, FailingDec::static_type()).unwrap();
    }
}

#[test]
fn failed_branch_is_removed_and_not_rebuilt_per_frame() {
    init().unwrap();
    failing::register();
    let sink = gst_app::AppSink::builder().caps(&gst::Caps::builder("video/x-raw").build()).sync(false).build();
    let p = VideoPipeline::new_with_sink(Some("pvtestfailingdec"), sink.clone().upcast()).unwrap();
    p.play().unwrap();
    let pipeline = sink.parent().unwrap().downcast::<gst::Bin>().unwrap();
    assert!(p.set_branch(StreamKind::Direct, LegId::for_test(1)).is_err());
    assert_eq!(pipeline.children().len(), 1, "only the sink stays");
    let pusher = p.frame_pusher();
    let data = std::fs::read(fake_kvmd::testdata("clip-240p.h264")).unwrap();
    for au in split_access_units(&data).into_iter().cycle().take(50) {
        pusher.push(au.key, au.data);
    }
    assert_eq!(pipeline.children().len(), 1, "only the sink stays");
    assert_eq!(failing::CREATED.load(std::sync::atomic::Ordering::SeqCst), 1, "built once, never per frame");
    // A new leg tries again (and fails again, cleanly).
    assert!(p.set_branch(StreamKind::Direct, LegId::for_test(2)).is_err());
    assert_eq!(pipeline.children().len(), 1);
    assert_eq!(failing::CREATED.load(std::sync::atomic::Ordering::SeqCst), 2);
    p.stop();
}
