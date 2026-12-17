//! The Guide lines that draw instead of act: `point`, `circle`, `arrow`,
//! `highlight` and `clear` (the v1 ink lines the brain sends a client without
//! the `draw` capability). They never post input.
//!
//! ```text
//! point X Y "label"     circle X Y R     arrow X1 Y1 X2 Y2
//! highlight X Y W H     clear
//! ```
//!
//! Coordinates arrive in pixels of the frame the model looked at;
//! [`Ink::on_screen`] maps them to global points for the client's overlay.

use serde_json::{Value, json};

use crate::plan::Mapping;

#[derive(Debug, Clone, PartialEq)]
pub enum Ink {
    Point {
        x: f64,
        y: f64,
        label: String,
    },
    Circle {
        x: f64,
        y: f64,
        r: f64,
    },
    Arrow {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
    /// An outlined rectangle, top-left corner and size.
    Highlight {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    },
    Clear,
}

/// The text between the first and the last double quote.
fn quoted(rest: &str) -> String {
    match (rest.find('"'), rest.rfind('"')) {
        (Some(a), Some(b)) if b > a => rest[a + 1..b].replace("\\\"", "\""),
        _ => String::new(),
    }
}

/// The numbers before any quoted label, separated by spaces or commas.
fn numbers(rest: &str) -> Vec<f64> {
    rest.split('"')
        .next()
        .unwrap_or_default()
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .map_while(|t| t.parse::<f64>().ok().filter(|n| n.is_finite()))
        .collect()
}

/// A drawing line, or None when `line` is another kind of line. Err: a
/// drawing verb with the wrong numbers.
pub fn parse(line: &str) -> Option<Result<Ink, String>> {
    let line = line.trim();
    let (verb, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let n = numbers(rest);
    let need = |count: usize, ink: Ink| {
        if n.len() == count {
            Ok(ink)
        } else {
            Err(format!("{verb} needs {count} numbers"))
        }
    };
    let at = |i: usize| n.get(i).copied().unwrap_or_default();
    Some(match verb {
        "point" => {
            // `point "Click the Apply button"` is the pointer model's line,
            // not a drawing.
            if n.is_empty() {
                return None;
            }
            need(
                2,
                Ink::Point {
                    x: at(0),
                    y: at(1),
                    label: quoted(rest),
                },
            )
        }
        "circle" => need(
            3,
            Ink::Circle {
                x: at(0),
                y: at(1),
                r: at(2),
            },
        )
        .and_then(|ink| {
            if at(2) > 0.0 {
                Ok(ink)
            } else {
                Err("circle needs a radius above 0".into())
            }
        }),
        "arrow" => need(
            4,
            Ink::Arrow {
                x1: at(0),
                y1: at(1),
                x2: at(2),
                y2: at(3),
            },
        ),
        "highlight" => need(
            4,
            Ink::Highlight {
                x: at(0),
                y: at(1),
                w: at(2),
                h: at(3),
            },
        )
        .and_then(|ink| {
            if at(2) > 0.0 && at(3) > 0.0 {
                Ok(ink)
            } else {
                Err("highlight needs a width and a height above 0".into())
            }
        }),
        "clear" if rest.trim().is_empty() => Ok(Ink::Clear),
        _ => return None,
    })
}

impl Ink {
    /// The same drawing in global points: frame pixels through `m`. A point
    /// outside the frame is pulled to its edge, so a box the model drew a
    /// little too wide still shows.
    pub fn on_screen(&self, m: &Mapping) -> Ink {
        let sx = m.region[2] / m.frame[0].max(1) as f64;
        let sy = m.region[3] / m.frame[1].max(1) as f64;
        let gx = |px: f64| m.region[0] + px.clamp(0.0, m.frame[0] as f64) * sx;
        let gy = |py: f64| m.region[1] + py.clamp(0.0, m.frame[1] as f64) * sy;
        match self {
            Ink::Point { x, y, label } => Ink::Point {
                x: gx(*x),
                y: gy(*y),
                label: label.clone(),
            },
            Ink::Circle { x, y, r } => Ink::Circle {
                x: gx(*x),
                y: gy(*y),
                r: r * (sx + sy) / 2.0,
            },
            Ink::Arrow { x1, y1, x2, y2 } => Ink::Arrow {
                x1: gx(*x1),
                y1: gy(*y1),
                x2: gx(*x2),
                y2: gy(*y2),
            },
            Ink::Highlight { x, y, w, h } => {
                let (left, top) = (gx(*x), gy(*y));
                Ink::Highlight {
                    x: left,
                    y: top,
                    w: gx(x + w) - left,
                    h: gy(y + h) - top,
                }
            }
            Ink::Clear => Ink::Clear,
        }
    }

    /// One JSON object for an overlay program: `shape` and its numbers.
    pub fn to_json(&self) -> Value {
        match self {
            Ink::Point { x, y, label } => json!({ "shape": "point", "x": x, "y": y, "label": label }),
            Ink::Circle { x, y, r } => json!({ "shape": "circle", "x": x, "y": y, "r": r }),
            Ink::Arrow { x1, y1, x2, y2 } => json!({ "shape": "arrow", "x1": x1, "y1": y1, "x2": x2, "y2": y2 }),
            Ink::Highlight { x, y, w, h } => json!({ "shape": "rect", "x": x, "y": y, "w": w, "h": h }),
            Ink::Clear => json!({ "shape": "clear" }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_v1_ink_lines_parse() {
        assert_eq!(
            parse("point 10 20 \"the \\\"Save\\\" button\""),
            Some(Ok(Ink::Point {
                x: 10.0,
                y: 20.0,
                label: "the \"Save\" button".into()
            }))
        );
        assert_eq!(
            parse("point 10, 20"),
            Some(Ok(Ink::Point {
                x: 10.0,
                y: 20.0,
                label: String::new()
            }))
        );
        assert_eq!(
            parse("point \"Click the Apply button\""),
            None,
            "the pointer model's line"
        );
        assert_eq!(
            parse("circle 5 6 30"),
            Some(Ok(Ink::Circle {
                x: 5.0,
                y: 6.0,
                r: 30.0
            }))
        );
        assert_eq!(
            parse("arrow 1 2 3 4"),
            Some(Ok(Ink::Arrow {
                x1: 1.0,
                y1: 2.0,
                x2: 3.0,
                y2: 4.0
            }))
        );
        assert_eq!(
            parse(" highlight 100 200 300 50 "),
            Some(Ok(Ink::Highlight {
                x: 100.0,
                y: 200.0,
                w: 300.0,
                h: 50.0
            }))
        );
        assert_eq!(parse("clear"), Some(Ok(Ink::Clear)));
        for bad in [
            "circle 5 6",
            "circle 5 6 0",
            "arrow 1 2 3",
            "highlight 1 2 3",
            "highlight 1 2 0 5",
            "point 1",
        ] {
            assert!(matches!(parse(bad), Some(Err(_))), "{bad}");
        }
        for other in [
            "click 10 20",
            "say \"highlight 1 2 3 4\"",
            "clear the field",
            "type \"x\"",
            "",
        ] {
            assert_eq!(parse(other), None, "{other}");
        }
    }

    #[test]
    fn frame_pixels_become_global_points() {
        // A 2560x1440 monitor at 100,50, sent as a 1280x720 frame.
        let m = Mapping {
            region: [100.0, 50.0, 2560.0, 1440.0],
            frame: [1280, 720],
        };
        assert_eq!(
            Ink::Highlight {
                x: 10.0,
                y: 20.0,
                w: 100.0,
                h: 50.0
            }
            .on_screen(&m),
            Ink::Highlight {
                x: 120.0,
                y: 90.0,
                w: 200.0,
                h: 100.0
            }
        );
        assert_eq!(
            Ink::Circle {
                x: 640.0,
                y: 360.0,
                r: 10.0
            }
            .on_screen(&m),
            Ink::Circle {
                x: 1380.0,
                y: 770.0,
                r: 20.0
            }
        );
        // A box past the right edge ends at the edge.
        assert_eq!(
            Ink::Highlight {
                x: 1200.0,
                y: 0.0,
                w: 500.0,
                h: 10.0
            }
            .on_screen(&m),
            Ink::Highlight {
                x: 2500.0,
                y: 50.0,
                w: 160.0,
                h: 20.0
            }
        );
        assert_eq!(Ink::Clear.on_screen(&m), Ink::Clear);
        assert_eq!(
            Ink::Highlight {
                x: 1.0,
                y: 2.0,
                w: 3.0,
                h: 4.0
            }
            .to_json(),
            json!({ "shape": "rect", "x": 1.0, "y": 2.0, "w": 3.0, "h": 4.0 })
        );
    }
}
