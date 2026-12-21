//! Generate only internal numeric FFmpeg expressions from validated R4 curves.
use freecut_core::{
    Clip,
    animation::{Curve, Ease, Property, base_geometry},
};
use std::fmt::Write as _;

pub(crate) fn value(curve: &Curve, component: usize, time: &str, fallback: f64) -> String {
    let keys = curve.keys();
    let Some(last) = keys.last() else {
        return number(fallback);
    };
    if keys.len() == 1 {
        return number(last.value[component]);
    }
    let mut tail = number(last.value[component]);
    for pair in keys.windows(2).rev() {
        let [a, b] = [pair[0], pair[1]];
        let ta = a.source_ms;
        let tb = b.source_ms;
        let v = number(a.value[component]);
        let delta = number(b.value[component] - a.value[component]);
        let p = format!("clip(({time}-{ta})/{},0,1)", tb - ta);
        let interval = match a.ease {
            Ease::Hold => v,
            Ease::Linear => format!("({v}+({delta})*{p})"),
            Ease::Smooth => format!("({v}+({delta})*{p}*{p}*(3-2*{p}))"),
        };
        tail = format!("if(lt({time},{tb}),{interval},{tail})");
    }
    tail
}
fn number(value: f64) -> String {
    format!("{value:.10}")
}
fn source_time(clip: &Clip, time: &str, offset: f64) -> String {
    format!(
        "({}+{}*max(0,({time})+({})))",
        number(clip.source_in * 1000.0),
        number(clip.speed * 1000.0),
        number(offset)
    )
}

pub(crate) struct VideoTail {
    pub x: String,
    pub y: String,
    pub enable: String,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn video(
    graph: &mut String,
    index: usize,
    clip: &Clip,
    source: [u32; 2],
    canvas: [u32; 2],
    fps: u32,
    image: bool,
    len: f64,
    span: freecut_core::animation::FrameSpan,
    exact: Option<&crate::timing::ExactClip>,
) -> VideoTail {
    let time = source_time(clip, "t", span.phase);
    let opacity_time = source_time(clip, "T", span.phase);
    let keyed_geometry = clip.animation.geometry_animated();
    let base = if keyed_geometry {
        base_geometry(clip.framing, source, canvas)
    } else {
        clip.transform.place(clip.framing, source, canvas)
    };
    let [cx, cy, cw, ch] = base.source;
    if [cw, ch] != source {
        let _ = write!(graph, "crop={cw}:{ch}:{cx}:{cy}:exact=1,");
    }
    let count = span.frames();
    if image {
        let _ = write!(graph, "tpad=stop_mode=clone:stop_duration={},", number(len));
    }
    // Pad a CFR stream, not the source's nominal average rate: a VFR source
    // may have far less than one nominal frame in the usual 2/fps allowance.
    let round = if exact.is_some() { ":round=up" } else { "" };
    let _ = write!(
        graph,
        "fps={fps}:start_time=0:eof_action=pass{round},tpad=stop_mode=clone:stop_duration={},trim=end_frame={count},setpts=PTS-STARTPTS,",
        number(len + 1.0 / f64::from(fps))
    );
    if !clip.animation.opacity.is_empty() {
        let gain = value(
            &clip.animation.opacity,
            0,
            &opacity_time,
            f64::from(clip.transform.opacity()),
        );
        let dur = number((count + 1) as f64 / f64::from(fps));
        let _ = writeln!(graph, "format=rgba,split[fg{index}][srca{index}];");
        let _ = writeln!(
            graph,
            "[srca{index}]extractplanes=a,format=gray[a{index}r];"
        );
        // Temporal expression is evaluated only on a 2x2 grayscale stream.
        // Multiply the original alpha before any dynamic scaling.
        let _ = writeln!(
            graph,
            "nullsrc=s=2x2:r={fps}:d={dur},format=gray,geq=lum='round(255*({gain})/100)',scale={cw}:{ch},format=gray,trim=end_frame={count}[m{index}];\n[a{index}r][m{index}]blend=all_mode=multiply:shortest=1[aa{index}];\n[fg{index}][aa{index}]alphamerge,"
        );
    } else if clip.transform.opacity() < 100 {
        let _ = write!(
            graph,
            "format=rgba,colorchannelmixer=aa={},",
            number(f64::from(clip.transform.opacity()) / 100.0)
        );
    }
    let [bw, bh] = base.size;
    let [dx, dy] = base.offset;
    let (x, y) = if keyed_geometry {
        let scale = value(
            &clip.animation.scale,
            0,
            &time,
            f64::from(clip.transform.scale.clamp(10, 200)),
        );
        let even = |v: u32| format!("max(2,2*floor({v}*({scale})/200+0.5))");
        let w = even(bw);
        let h = even(bh);
        let _ = write!(graph, "scale=w='{w}':h='{h}':eval=frame,");
        let global_source_time = source_time(clip, "t", -clip.track_start);
        let p = |axis, extent: &str, overlay: &str| {
            let default = if axis == 0 {
                clip.transform.x
            } else {
                clip.transform.y
            };
            let val = value(
                clip.animation.curve(Property::Position),
                axis,
                &global_source_time,
                f64::from(default.clamp(-100, 100)),
            );
            format!("'2*trunc((({extent}-{overlay})/2+{extent}*({val})/200)/2)'")
        };
        (p(0, "main_w", "overlay_w"), p(1, "main_h", "overlay_h"))
    } else {
        let _ = write!(graph, "scale={bw}:{bh},");
        (dx.to_string(), dy.to_string())
    };
    graph.push_str("setsar=1,");
    if clip.video_fade.effective_duration(len) > 0.0
        || clip.video_fade_out.effective_duration(len) > 0.0
    {
        // FFmpeg's fade uses studio-level black for yuva420p10le, but not
        // yuva420p. Fading the latter corrupts RGB and the coverage contrast.
        graph.push_str("format=yuva420p10le,");
        if span.phase > 0.0 {
            let _ = write!(graph, "settb=AVTB,setpts=PTS+{}/TB,", number(span.phase));
        }
        crate::export::push_fades(graph, "fade", clip.video_fade, clip.video_fade_out, len);
    }
    graph.push_str("format=yuva420p,");
    let _ = writeln!(graph, "settb=1/{fps},setpts=N+{}[v{index}];", span.first);
    VideoTail {
        x,
        y,
        enable: format!(
            "gte(round(t*{fps}),{})*lt(round(t*{fps}),{})",
            exact.map_or(span.first, |c| c.visible_start.max(span.first)),
            span.end
        ),
    }
}
