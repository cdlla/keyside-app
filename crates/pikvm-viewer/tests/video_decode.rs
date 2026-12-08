use std::sync::{Arc, Mutex};
use std::time::Duration;

use fake_kvmd::annexb::split_access_units;
use gst::prelude::*;
use kvmd_client::session::LegId;
use kvmd_client::stream::StreamKind;
use pikvm_viewer::video::*;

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
    // Explicit 30 fps timestamps: the live appsrc would otherwise stamp the burst with arrival times.
    let mut n = 0u64;
    for clip in clips {
        let data = std::fs::read(fake_kvmd::testdata(clip)).unwrap();
        for au in split_access_units(&data) {
            pusher.push_at(au.key, au.data, Duration::from_millis(n * 33));
            n += 1;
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

#[test]
fn decodes_test_clip_headless() {
    init().unwrap();
    for d in DECODER_PREFERENCE.iter().filter(|d| gst::ElementFactory::find(d).is_some()) {
        assert_eq!(decode(d, &["clip-240p.h264"]), (60, vec![(320, 240)]), "decoder {d}");
    }
}
#[test]
fn decoders_survive_resolution_change() {
    init().unwrap();
    for d in DECODER_PREFERENCE.iter().filter(|d| gst::ElementFactory::find(d).is_some()) {
        assert_eq!(decode(d, &["clip-240p.h264", "clip-360p.h264"]), (90, vec![(320, 240), (480, 360)]), "decoder {d}");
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

#[test]
fn local_support_reports_jpegdec() {
    init().unwrap();
    assert_eq!(local_support().mjpeg, gst::ElementFactory::find("jpegdec").is_some());
}
