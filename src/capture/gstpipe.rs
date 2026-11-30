//! A PipeWire stream read through GStreamer: the pipeline, and its samples as pictures.

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;

use super::Image;

/// A capture pipeline; it stops when it goes (one dropped while playing keeps its threads and its
/// PipeWire connection).
pub(super) struct Pipe {
    pub(super) p: gst::Pipeline,
    pub(super) sink: gst_app::AppSink,
    src: gst::Element,
    woken: std::sync::OnceLock<()>,
}

impl Pipe {
    /// Has the agent woken as samples come, from now on; they stay to be pulled.
    pub(super) fn wake_with(&self, wake: &super::Waker) {
        self.woken.get_or_init(|| {
            let wake = wake.clone();
            let callbacks = gst_app::AppSinkCallbacks::builder()
                .new_sample(move |_| {
                    super::wake(&wake);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build();
            self.sink.set_callbacks(callbacks);
        });
    }

    /// The size the stream sends now, before any scaling here.
    pub(super) fn source_size(&self) -> Option<(usize, usize)> {
        let caps = self.src.static_pad("src")?.current_caps()?;
        let s = caps.structure(0)?;
        Some((s.get::<i32>("width").ok()? as usize, s.get::<i32>("height").ok()? as usize))
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        let _ = self.p.set_state(gst::State::Null);
    }
}

/// `source` is what pipewiresrc reads: "path=NODE", or "fd=FD path=NODE" for a portal stream.
pub(super) fn pipeline(source: &str, size: Option<(usize, usize)>) -> Result<Pipe, String> {
    let caps = match size {
        Some((w, h)) => format!(",width={w},height={h},pixel-aspect-ratio=1/1"),
        None => String::new(),
    };
    let desc = format!(
        "pipewiresrc name=src {source} do-timestamp=true keepalive-time=250 \
         ! queue leaky=downstream max-size-buffers=1 \
         ! videoconvert n-threads=2 ! videoscale method=1 add-borders=false n-threads=2 \
         ! video/x-raw,format=BGRx{caps} \
         ! appsink name=sink max-buffers=1 drop=true sync=false"
    );
    let p = gst::parse::launch(&desc)
        .map_err(|e| format!("GNOME capture pipeline: {e}"))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "GNOME capture pipeline is not a pipeline".to_string())?;
    let sink =
        p.by_name("sink").and_then(|s| s.downcast::<gst_app::AppSink>().ok()).ok_or("GNOME capture sink missing")?;
    let src = p.by_name("src").ok_or("GNOME capture source missing")?;
    let pipe = Pipe { p, sink, src, woken: std::sync::OnceLock::new() };
    pipe.p.set_state(gst::State::Playing).map_err(|e| format!("GNOME capture did not start: {e}"))?;
    Ok(pipe)
}

pub(super) fn to_image(sample: &gst::Sample) -> Result<Image, String> {
    let caps = sample.caps().ok_or("frame without caps")?;
    let info = gst_video::VideoInfo::from_caps(caps).map_err(|e| e.to_string())?;
    let buf = sample.buffer().ok_or("frame without buffer")?;
    let map = buf.map_readable().map_err(|e| e.to_string())?;
    Ok(Image {
        w: info.width() as usize,
        h: info.height() as usize,
        stride: info.stride()[0] as usize,
        data: map.as_slice().to_vec(),
    })
}
