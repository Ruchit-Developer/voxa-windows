//! The recording overlay is driven by the existing 50 ms peak samples.
//! Its animation never delays delivery or starting the next recording.
use gpui::*;
use std::time::{Duration, Instant};

pub const FOREST: u32 = 0x163c2b;
// Same five inks as VoxaPrint in dashboard.h.
const INKS: [u32; 5] = [0x77b58c, 0xc1dba4, 0xfff3d3, 0xffb276, 0xff804e];
const GATHER: f32 = 0.42;
const FINISH: f32 = 0.68;

#[derive(Clone, Copy)]
pub struct Frame {
    time: f32,
    levels: [f32; 12],
    processing: f32,
    done: f32,
}

pub struct Transition {
    start: Instant,
    last: Frame,
    success: Option<Instant>,
}

impl Transition {
    pub fn new(last: Frame) -> Self {
        Self {
            start: Instant::now(),
            last,
            success: None,
        }
    }

    pub fn complete(&mut self) -> Duration {
        let now = Instant::now();
        // Let even a very fast paste finish detaching the threads.
        let success = now.max(self.start + Duration::from_secs_f32(GATHER));
        self.success = Some(success);
        success - now + Duration::from_secs_f32(FINISH)
    }

    pub fn frame(&self) -> Frame {
        let now = Instant::now();
        Frame {
            processing: (now - self.start).as_secs_f32(),
            done: self
                .success
                .map_or(0., |at| now.saturating_duration_since(at).as_secs_f32()),
            ..self.last
        }
    }
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}

impl Frame {
    pub fn recording(elapsed: Duration, levels: [f32; 12]) -> Self {
        Self {
            time: elapsed.as_secs_f32(),
            levels,
            processing: 0.,
            done: 0.,
        }
    }

    fn width(self) -> f32 {
        112. - 36. * smooth(self.processing / GATHER)
    }

    // u runs from -1 to 1 along a strand. Recent peaks travel out from the centre.
    fn silk(&self, u: f32, band: f32) -> (f32, f32) {
        let index = 10. - u.abs() * 8.;
        let i = index as usize;
        let level = self.levels[i] * 0.45 + self.levels[i + 1] * 0.4 + self.levels[i - 1] * 0.15;
        let phase = u * 5.5 - self.time * 4.1 + band * 0.42;
        let envelope = (u * std::f32::consts::FRAC_PI_2).cos();
        let wave = phase.sin() + 0.28 * (phase * 1.7 + self.time * 2.).sin();
        (
            47. * u,
            envelope * ((1.2 + level * 4.5) * wave + band * 0.95),
        )
    }

    pub fn element(self) -> impl IntoElement {
        div()
            .w(px(self.width()))
            .h(px(26.))
            .rounded_full()
            .bg(rgb(FOREST))
            .opacity(1. - smooth((self.done - 0.48) / 0.2))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let center = bounds.center();
                        let at = |(x, y): (f32, f32)| center + point(px(x), px(y));
                        let gather = smooth(self.processing / GATHER);
                        let settle = smooth(self.done / 0.26);
                        for (j, ink) in INKS.into_iter().enumerate() {
                            let band = j as f32 - 2.;
                            if gather < 1. {
                                let mut line = PathBuilder::stroke(px(1.05));
                                for i in 0..=64 {
                                    let u = (i as f32 / 32. - 1.) * (1. - gather);
                                    let p = at(self.silk(u, band));
                                    if i == 0 {
                                        line.move_to(p)
                                    } else {
                                        line.line_to(p)
                                    }
                                }
                                if let Ok(path) = line.build() {
                                    window.paint_path(
                                        path,
                                        Hsla::from(rgb(ink)).opacity(1. - gather),
                                    );
                                }
                            }
                            if gather == 0. {
                                continue;
                            }
                            for i in 0..32 {
                                let u = (i as f32 + 0.5) / 16. - 1.;
                                let (x, y) = self.particle(u, band, gather, settle);
                                let radius = 0.55 + 0.12 * ((i + j) % 3) as f32;
                                let color = if settle > 0.9 { INKS[3] } else { ink };
                                let rect = Bounds::new(
                                    at((x - radius, y - radius)),
                                    size(px(2. * radius), px(2. * radius)),
                                );
                                window.paint_quad(
                                    fill(
                                        rect,
                                        Hsla::from(rgb(color))
                                            .opacity((gather * 3.).min(1.) * 0.85),
                                    )
                                    .corner_radii(px(radius)),
                                );
                            }
                        }
                        if settle > 0. {
                            let mut v = PathBuilder::stroke(px(1.25));
                            v.move_to(at((-7.5, -6.5)));
                            v.line_to(at((0., 6.5)));
                            v.line_to(at((7.5, -6.5)));
                            if let Ok(path) = v.build() {
                                window.paint_path(path, Hsla::from(rgb(INKS[2])).opacity(settle));
                            }
                        }
                    },
                )
                .size_full(),
            )
    }

    fn particle(&self, u: f32, band: f32, gather: f32, settle: f32) -> (f32, f32) {
        let (x, y) = self.silk(u, band);
        let seed = u * 83. + band * 14.;
        let drift = seed + self.processing * 5.;
        // Stay in motion until delivery succeeds, however long cleanup takes.
        let dx = 23. * u + 3. * drift.cos();
        let dy = 4. * (u * 5. - self.processing * 6. + band * 0.4).sin() + 2. * drift.sin();
        let mix = |start: f32, middle: f32, end: f32| {
            (start * (1. - gather) + middle * gather) * (1. - settle) + end * settle
        };
        (
            mix(x, dx, 7.5 * u + band * 0.32),
            mix(y, dy, 6.5 - 13. * u.abs()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, Frame, GATHER, smooth};
    #[test]
    fn silk_and_particles_fit_the_borderless_capsule() {
        let mut f = Frame::recording(Duration::ZERO, [1.; 12]);
        assert_eq!(f.width(), 112.);
        for n in 0..=100 {
            f.processing = n as f32 * 0.01;
            f.time = n as f32 * 0.1;
            let gather = smooth(f.processing / GATHER);
            for j in -2..=2 {
                for i in -32..=32 {
                    let u = i as f32 / 32.;
                    let (x, y) = f.particle(u, j as f32, gather, 0.);
                    let edge = (x.abs() - f.width() / 2. + 13.).max(0.);
                    assert!(edge.hypot(y) < 12.);
                    assert_eq!(f.particle(u, j as f32, 0., 0.), f.silk(u, j as f32));
                }
            }
        }
        assert_eq!(f.width(), 76.);
        assert_eq!(f.particle(0., 0., 1., 1.), (0., 6.5));
        assert_eq!(f.particle(-1., 0., 1., 1.), (-7.5, -6.5));
    }
}
