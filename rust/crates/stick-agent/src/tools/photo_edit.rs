//! Change a photo he sent: `edit_image`. The steps run in order on a copy;
//! his original is never written over, and the copy goes to him with the
//! reply. The picture work itself is `stick_media::photoedit`.

#![deny(unsafe_code)]

use crate::tools_approval::{str_arg, wrap_untrusted};
use crate::tools_office_edit::{file_name, open_input, output_path, report, write_output};
use async_trait::async_trait;
use serde_json::{json, Value};
use stick_core::{AccessMode, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use stick_media::photoedit::{self, Format, Layout, Region, Step};
use stick_safety::deny;

const PHOTO_EXTS: &[&str] = &["jpg", "jpeg", "png"];
const MAX_STEPS: usize = 20;
const MAX_COMBINED: usize = 12;

pub struct EditImageTool {
    deny_cfg: Option<deny::DenyConfig>,
}

impl EditImageTool {
    pub fn new(deny_cfg: Option<deny::DenyConfig>) -> Self {
        Self { deny_cfg }
    }
}

fn num(s: &Value, k: &str) -> Option<f64> {
    match s.get(k) {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(t)) => t.trim().trim_end_matches(['%', 'x']).trim().parse().ok(),
        _ => None,
    }
}

fn whole(s: &Value, k: &str) -> Option<u32> {
    num(s, k).filter(|v| v.is_finite() && *v >= 1.0 && *v <= 100_000.0).map(|v| v.round() as u32)
}

/// A box from x, y, width, height: parts of the picture when every number is
/// 1 or less (or `unit` says "fraction"), pixels otherwise.
fn region(s: &Value) -> Option<Region> {
    let (x, y, w, h) = (num(s, "x")?, num(s, "y")?, num(s, "width")?, num(s, "height")?);
    if ![x, y, w, h].iter().all(|v| v.is_finite() && *v >= 0.0) {
        return None;
    }
    let unit = str_arg(s, "unit").to_ascii_lowercase();
    let fraction = match unit.as_str() {
        "px" | "pixels" | "pixel" => false,
        "fraction" | "fractions" | "part" => true,
        _ => [x, y, w, h].iter().all(|v| *v <= 1.0),
    };
    Some(if fraction {
        Region::Fraction { x, y, w, h }
    } else {
        Region::Pixels { x: x.round() as u32, y: y.round() as u32, w: w.round() as u32, h: h.round() as u32 }
    })
}

fn format_named(name: &str) -> Result<Format, String> {
    match name.trim().trim_start_matches('.').to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => Ok(Format::Jpeg),
        "png" => Ok(Format::Png),
        other => Err(format!(
            "a {} file can't be made here (only JPG and PNG), so it stays as it was",
            if other.is_empty() { "picture" } else { other }.to_ascii_uppercase()
        )),
    }
}

/// His words for one step, turned into a picture step. Files to combine are
/// opened with the same checks as the photo itself.
fn parse_step(s: &Value, ctx: &ToolContext, deny_cfg: Option<&deny::DenyConfig>, left_out: &mut Vec<Step>) -> Step {
    let what = str_arg(s, "do").trim().to_ascii_lowercase().replace([' ', '-'], "_");
    match what.as_str() {
        "crop" => {
            if let Some(a) = s.get("aspect").and_then(Value::as_str).filter(|a| !a.trim().is_empty()) {
                let a = a.trim().to_ascii_lowercase();
                let parts: Vec<u32> = if a == "square" {
                    vec![1, 1]
                } else {
                    a.split([':', 'x', '/']).filter_map(|p| p.trim().parse().ok()).collect()
                };
                return match parts.as_slice() {
                    [w, h] if *w > 0 && *h > 0 => Step::CropAspect(*w, *h),
                    _ => Step::CannotDo(format!("cropping to \"{a}\": give the shape as width:height, e.g. 1:1")),
                };
            }
            if s.get("square").and_then(Value::as_bool) == Some(true) {
                return Step::CropAspect(1, 1);
            }
            match region(s) {
                Some(r) => Step::Crop(r),
                None => Step::CannotDo("the crop needs x, y, width and height, or an aspect like 1:1".to_string()),
            }
        }
        "rotate" | "turn" => {
            let deg = num(s, "degrees").or_else(|| num(s, "angle"));
            let dir = str_arg(s, "direction").to_ascii_lowercase();
            let deg = match (deg, dir.as_str()) {
                (Some(d), "left" | "anticlockwise" | "counterclockwise") => -d,
                (Some(d), _) => d,
                (None, "left" | "anticlockwise" | "counterclockwise") => -90.0,
                (None, _) => 90.0,
            };
            Step::Rotate(deg.round() as i32)
        }
        "flip" | "mirror" => {
            let dir = str_arg(s, "direction").to_ascii_lowercase();
            Step::Flip { horizontal: !matches!(dir.as_str(), "vertical" | "vertically" | "up_down" | "top_bottom") }
        }
        "resize" | "scale" => {
            Step::Resize { width: whole(s, "width"), height: whole(s, "height"), max_side: whole(s, "max_side") }
        }
        "fit_under" | "compress" | "shrink" => {
            let kb = num(s, "max_kb").or_else(|| num(s, "max_mb").map(|mb| mb * 1024.0));
            match kb.filter(|k| k.is_finite() && *k >= 5.0) {
                Some(kb) => Step::FitUnder((kb * 1024.0) as u64),
                None => Step::CannotDo("the size to fit under needs max_kb or max_mb (at least 5 KB)".to_string()),
            }
        }
        "convert" | "format" => match format_named(str_arg(s, "format")) {
            Ok(f) => Step::Convert(f),
            Err(why) => Step::CannotDo(why),
        },
        "brightness" | "brighten" => {
            let amount = num(s, "amount").unwrap_or(20.0);
            let amount = if what == "brighten" { amount.abs() } else { amount };
            Step::Brightness(amount.round() as i32)
        }
        "darken" => Step::Brightness(-(num(s, "amount").unwrap_or(20.0).abs().round() as i32)),
        "contrast" => Step::Contrast(num(s, "amount").unwrap_or(20.0) as f32),
        "grayscale" | "greyscale" | "black_and_white" | "bw" => Step::Grayscale,
        "blur" => {
            let strength = match str_arg(s, "strength").to_ascii_lowercase().as_str() {
                "light" | "low" | "soft" => 1,
                "strong" | "high" | "heavy" => 3,
                _ => 2,
            };
            let has_box = ["x", "y", "width", "height"].iter().any(|k| s.get(*k).is_some());
            match (has_box, region(s)) {
                (false, _) => Step::Blur { region: None, strength },
                (true, Some(r)) => Step::Blur { region: Some(r), strength },
                (true, None) => Step::CannotDo("the box to blur needs x, y, width and height".to_string()),
            }
        }
        "pixelate" => match region(s) {
            Some(r) => Step::Pixelate(r),
            None => Step::CannotDo("the box to pixelate needs x, y, width and height".to_string()),
        },
        "text" | "caption" | "add_text" => Step::CannotDo(
            "adding words onto a photo can't be done here yet: nothing here can draw letters. Offer to put them in the message with the photo instead".to_string(),
        ),
        "combine" | "collage" | "side_by_side" => {
            let layout = match str_arg(s, "layout").to_ascii_lowercase().as_str() {
                "column" | "vertical" | "stacked" | "stack" => Layout::Column,
                "grid" | "collage" => Layout::Grid,
                "row" | "horizontal" | "side_by_side" => Layout::Row,
                _ if what == "collage" => Layout::Grid,
                _ => Layout::Row,
            };
            let paths: Vec<String> = s
                .get("with")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            if paths.is_empty() {
                return Step::CannotDo("combining needs the other photos in \"with\"".to_string());
            }
            if paths.len() > MAX_COMBINED - 1 {
                return Step::CannotDo(format!("at most {MAX_COMBINED} photos can go in one picture"));
            }
            let mut others = Vec::new();
            for p in &paths {
                match open_input(p, ctx, deny_cfg, PHOTO_EXTS) {
                    Ok((path, bytes)) => others.push((file_name(&path), bytes)),
                    Err(out) => left_out.push(Step::CannotDo(format!(
                        "{} was left out: {}",
                        p.rsplit('/').next().unwrap_or(p),
                        out.text.trim_start_matches("error: ").trim_end_matches(" Nothing was changed.")
                    ))),
                }
            }
            Step::Combine { others, layout }
        }
        "" => Step::CannotDo("a step with no \"do\" was skipped".to_string()),
        other => Step::CannotDo(format!("\"{other}\" is not something that can be done to a photo here")),
    }
}

#[async_trait]
impl Tool for EditImageTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit_image".to_string(),
            description: "Change a photo or picture he sent (JPG or PNG): crop (a box, or the middle to a shape like a square), rotate, flip, resize, make it fit under a file size, turn it into a JPG or PNG, brighter or darker, more or less contrast, black and white, blur the whole photo or a box, pixelate a box (a face, a number plate), or put several photos side by side, one under another or in a grid. Steps run in the order given. The photo is turned upright first and the copy carries no location. His original is never overwritten: the result is a new file (e.g. photo-edited.jpg) sent to him with your reply. A step that can't be done is named; say so. Boxes are x, y, width, height as parts of the picture from 0 to 1 (top-left is 0,0), e.g. look at the photo and give the plate's box. For WhatsApp: resize max_side 1600, then fit_under max_kb 500.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "The photo to change: where his attachment was saved."},
                    "steps": {
                        "type": "array",
                        "description": "Done in order. Each has \"do\": crop {x,y,width,height | aspect \"1:1\"}, rotate {degrees 90/180/270 clockwise, or direction left/right}, flip {direction horizontal/vertical}, resize {width | height | max_side, pixels}, fit_under {max_kb | max_mb}, convert {format jpg/png}, brightness {amount -100..100}, contrast {amount -100..100}, grayscale, blur {strength light/medium/strong; x,y,width,height for a box, none for the whole photo}, pixelate {x,y,width,height}, combine {with: [other photo paths], layout row/column/grid}, text (can't be done yet).",
                        "items": {
                            "type": "object",
                            "properties": {
                                "do": {"type": "string", "enum": ["crop", "rotate", "flip", "resize", "fit_under", "convert", "brightness", "contrast", "grayscale", "blur", "pixelate", "combine", "text"]},
                                "x": {"type": "number"}, "y": {"type": "number"},
                                "width": {"type": "number"}, "height": {"type": "number"},
                                "unit": {"type": "string", "enum": ["fraction", "px"]},
                                "aspect": {"type": "string"},
                                "degrees": {"type": "number"},
                                "direction": {"type": "string"},
                                "max_side": {"type": "number"},
                                "max_kb": {"type": "number"}, "max_mb": {"type": "number"},
                                "format": {"type": "string"},
                                "amount": {"type": "number"},
                                "strength": {"type": "string"},
                                "with": {"type": "array", "items": {"type": "string"}},
                                "layout": {"type": "string", "enum": ["row", "column", "grid"]},
                                "text": {"type": "string"}
                            },
                            "required": ["do"]
                        }
                    }
                },
                "required": ["path", "steps"]
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let raw = str_arg(&args, "path");
        if raw.is_empty() {
            return Err(ToolError::InvalidArgs("path is required".to_string()));
        }
        let given: Vec<Value> = args.get("steps").and_then(Value::as_array).cloned().unwrap_or_default();
        if given.is_empty() {
            return Err(ToolError::InvalidArgs("steps needs at least one {\"do\": ...}".to_string()));
        }
        if given.len() > MAX_STEPS {
            return Err(ToolError::InvalidArgs(format!("at most {MAX_STEPS} steps at a time")));
        }
        let (path, bytes) = match open_input(raw, ctx, self.deny_cfg.as_ref(), PHOTO_EXTS) {
            Ok(x) => x,
            Err(out) => return Ok(out),
        };
        let mut steps = Vec::new();
        for s in &given {
            // a photo to combine that could not be opened is named before the combining
            let mut left_out = Vec::new();
            let step = parse_step(s, ctx, self.deny_cfg.as_ref(), &mut left_out);
            steps.extend(left_out);
            steps.push(step);
        }
        let edited = match tokio::task::spawn_blocking(move || photoedit::edit(&bytes, &steps)).await {
            Ok(Ok(e)) => e,
            Ok(Err(why)) => {
                return Ok(ToolOutput::err(format!(
                    "error: {} could not be changed: {why}. No file was made.",
                    file_name(&path)
                )))
            }
            Err(e) => return Err(ToolError::Failed(format!("the photo edit stopped: {e}"))),
        };
        let rep = edited.report;
        if rep.done.is_empty() {
            let body = format!("Not changed (say so):\n- {}", rep.missed.join("\n- "));
            return Ok(ToolOutput::err(format!(
                "error: nothing could be done to {}. No file was made.\n{}",
                file_name(&path),
                wrap_untrusted("EDIT RESULT", &body)
            )));
        }
        let out = output_path(&path, ctx, "edited", edited.format.ext());
        write_output(&out, &edited.bytes, ctx, self.deny_cfg.as_ref())?;
        let extra = format!(
            "The copy is {}x{}, {} ({}); it carries no location or other camera details.",
            edited.width,
            edited.height,
            edited.format.name(),
            photoedit::size_words(edited.bytes.len() as u64)
        );
        Ok(ToolOutput::ok(report(&[out], &file_name(&path), &rep.done, &rep.missed, &extra)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, Rgb, RgbImage};
    use std::path::PathBuf;

    fn front(name: &str) -> (PathBuf, ToolContext) {
        let tmp = std::env::temp_dir().join(format!("stick-photo-edit-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("out")).unwrap();
        std::fs::create_dir_all(tmp.join("inbox")).unwrap();
        let ctx = ToolContext::front(tmp.clone(), 1, None, None);
        (tmp, ctx)
    }

    fn photo(w: u32, h: u32, format: Format) -> Vec<u8> {
        let img = DynamicImage::ImageRgb8(RgbImage::from_fn(w, h, |x, _| {
            if x < w / 2 {
                Rgb([200, 30, 30])
            } else {
                Rgb([30, 30, 200])
            }
        }));
        photoedit::encode(&img, format, 92).unwrap()
    }

    #[tokio::test]
    async fn a_photo_he_sent_is_edited_into_a_new_file_that_is_sent() {
        let (tmp, ctx) = front("steps");
        let src = tmp.join("inbox").join("u7-t1f-photo.jpg");
        let original = photo(400, 200, Format::Jpeg);
        std::fs::write(&src, &original).unwrap();
        let tool = EditImageTool::new(None);
        let out = tool
            .call(
                json!({"path": src.to_string_lossy(), "steps": [
                    {"do": "crop", "aspect": "1:1"},
                    {"do": "rotate", "direction": "left"},
                    {"do": "pixelate", "x": 0.25, "y": 0.25, "width": 0.5, "height": 0.5},
                    {"do": "grayscale"},
                    {"do": "resize", "max_side": 100},
                    {"do": "text", "text": "Happy birthday"},
                    {"do": "convert", "format": "png"}
                ]}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(out.ok, "{}", out.text);
        assert!(out.text.starts_with("Made photo-edited.png from u7-t1f-photo.jpg"), "{}", out.text);
        assert!(out.text.contains("cropped the middle to 1:1 (200x200)"), "{}", out.text);
        assert!(out.text.contains("adding words onto a photo can't be done here"), "{}", out.text);
        assert!(out.text.contains("100x100, PNG") && out.text.contains("no location"), "{}", out.text);
        let made = tmp.join("out").join("photo-edited.png");
        let pic = image::open(&made).unwrap().to_rgb8();
        assert_eq!(pic.dimensions(), (100, 100));
        assert!(pic.pixels().all(|p| p[0] == p[1] && p[1] == p[2]));
        assert_eq!(std::fs::read(&src).unwrap(), original, "his photo is not touched");
        assert_eq!(ctx.produced_files.lock().unwrap().clone(), vec!["photo-edited.png".to_string()]);

        // under a size: stays a JPG and fits
        let small = tool
            .call(json!({"path": src.to_string_lossy(), "steps": [{"do": "fit_under", "max_kb": 6}]}), &ctx)
            .await
            .unwrap();
        assert!(small.ok, "{}", small.text);
        let again = tmp.join("out").join("photo-edited.jpg");
        assert!(std::fs::metadata(&again).unwrap().len() <= 6 * 1024);

        // nothing that can be done: no file, and it says why
        let none = tool
            .call(json!({"path": src.to_string_lossy(), "steps": [{"do": "convert", "format": "webp"}]}), &ctx)
            .await
            .unwrap();
        assert!(!none.ok && none.text.contains("No file was made") && none.text.contains("WEBP"), "{}", none.text);
        assert!(!tmp.join("out").join("photo-edited-2.jpg").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn photos_are_combined_and_one_that_cannot_be_reached_is_named() {
        let (tmp, ctx) = front("combine");
        for (name, w) in [("a.png", 200), ("b.png", 100), ("c.jpg", 300)] {
            let f = if name.ends_with("png") { Format::Png } else { Format::Jpeg };
            std::fs::write(tmp.join("inbox").join(name), photo(w, 100, f)).unwrap();
        }
        let p = |n: &str| tmp.join("inbox").join(n).to_string_lossy().into_owned();
        let out = EditImageTool::new(None)
            .call(
                json!({"path": p("a.png"), "steps": [{"do": "combine", "with": [p("b.png"), p("c.jpg"), "/etc/shadow.png"], "layout": "row"}]}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(out.ok, "{}", out.text);
        assert!(out.text.contains("put 3 photos side by side"), "{}", out.text);
        assert!(out.text.contains("shadow.png was left out"), "{}", out.text);
        let pic = image::open(tmp.join("out").join("a-edited.png")).unwrap();
        assert_eq!((pic.width(), pic.height()), (200 + 100 + 300 + 2 * photoedit::GAP, 100));

        // a job can't reach his inbox, and the deny list holds
        let worker = ToolContext::worker(tmp.clone(), tmp.join("out").join("w1"), 1, None, 1, None, false);
        std::fs::create_dir_all(&worker.work_dir).unwrap();
        let fenced =
            EditImageTool::new(None).call(json!({"path": p("a.png"), "steps": [{"do": "grayscale"}]}), &worker).await;
        assert!(matches!(fenced, Ok(ref o) if !o.ok), "{fenced:?}");
        let cfg =
            deny::DenyConfig { deny_paths: vec![tmp.join("out").to_string_lossy().into_owned()], ..Default::default() };
        let denied =
            EditImageTool::new(Some(cfg)).call(json!({"path": p("a.png"), "steps": [{"do": "grayscale"}]}), &ctx).await;
        assert!(matches!(denied, Err(ToolError::Denied(_))), "{denied:?}");
        assert!(!tmp.join("out").join("a-edited-2.png").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
