use std::sync::{Arc, Mutex};
use std::time::Duration;

use fake_kvmd::annexb::split_access_units;
use gst::prelude::*;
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
