//! `make_chart`: "chart my spending by month", "graph my runs", "put a chart
//! in the slides". A PNG drawn here (bar, line or pie), or a spreadsheet with
//! a native chart over its own cells, or a deck with the chart on a slide.
//! The file goes in the out folder and is sent with the reply.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use stick_core::{tz, AccessMode, Clock, Store, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use stick_media::chart::{self, ChartKind, ChartSpec, Series};
use stick_media::{photo_pdf, sheetwrite, slidewrite};
use stick_store::logs::{self, day_number, day_string};

use crate::tools::record_produced_file;
use crate::tools_approval::str_arg;
use crate::tools_log::{open_book, period};

pub(crate) const TOOL: &str = "make_chart";

pub(crate) struct MakeChartTool {
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
    tz: String,
}

impl MakeChartTool {
    pub(crate) fn new(store: Arc<dyn Store>, clock: Arc<dyn Clock>, tz: String) -> Self {
        Self { store, clock, tz }
    }
}

fn invalid(s: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs(s.into())
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.trim().replace(',', "").parse().ok())
}

/// The chart's data from the arguments: labels, and series as a list of
/// `{name, values}` or one plain `values` list.
fn spec_from_args(args: &Value, kind: ChartKind) -> Result<ChartSpec, ToolError> {
    let labels: Vec<String> = args
        .get("labels")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).collect())
        .unwrap_or_default();
    let mut series = Vec::new();
    if let Some(list) = args.get("series").and_then(Value::as_array) {
        for (i, s) in list.iter().enumerate() {
            let (name, vals) = match s {
                Value::Object(o) => (
                    o.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                    o.get("values").and_then(Value::as_array).cloned().unwrap_or_default(),
                ),
                Value::Array(a) => (String::new(), a.clone()),
                _ => return Err(invalid(format!("series {} must be {{name, values}}", i + 1))),
            };
            let values: Option<Vec<f64>> = vals.iter().map(num).collect();
            let values = values.ok_or_else(|| invalid(format!("series {} has a value that is not a number", i + 1)))?;
            series.push(Series { name, values });
        }
    } else if let Some(vals) = args.get("values").and_then(Value::as_array) {
        let values: Option<Vec<f64>> = vals.iter().map(num).collect();
        series
            .push(Series { name: String::new(), values: values.ok_or_else(|| invalid("values must all be numbers"))? });
    }
    Ok(ChartSpec { title: str_arg(args, "title").to_string(), labels, series, kind })
}

fn month_word(m: &str) -> &'static str {
    match m {
        "01" => "Jan",
        "02" => "Feb",
        "03" => "Mar",
        "04" => "Apr",
        "05" => "May",
        "06" => "Jun",
        "07" => "Jul",
        "08" => "Aug",
        "09" => "Sep",
        "10" => "Oct",
        "11" => "Nov",
        _ => "Dec",
    }
}

/// "2 Jan" for a day.
fn day_label(day: &str) -> String {
    format!("{} {}", day[8..10].trim_start_matches('0'), month_word(&day[5..7]))
}

/// A chart of one of his logs, one bar or point per day, week or month.
/// Amounts are added up per bucket and empty buckets show as zero; a level
/// (weight) shows its latest value and skips buckets with none.
pub(crate) fn spec_from_log(
    store: &dyn Store,
    tz_name: &str,
    now: f64,
    log: &Value,
    kind: Option<ChartKind>,
    title: &str,
) -> Result<ChartSpec, ToolError> {
    let category = str_arg(log, "category");
    if category.is_empty() {
        return Err(invalid("log.category is required: which log to chart (run, water, study...)"));
    }
    let today = tz::day_in(tz_name, now).map_err(|e| ToolError::Failed(e.to_string()))?;
    let by = match str_arg(log, "by") {
        "" | "day" | "daily" => "day",
        "week" | "weekly" => "week",
        "month" | "monthly" => "month",
        other => return Err(invalid(format!("log.by {other:?}: use day, week or month"))),
    };
    let default_period = match by {
        "day" => "month",
        "week" | "month" => "year",
        _ => "all",
    };
    let word = if str_arg(log, "period").is_empty() { default_period } else { str_arg(log, "period") };
    let (from, to, words) = period(word, &today, str_arg(log, "from"), str_arg(log, "to")).map_err(invalid)?;
    let book = open_book(store)?;
    let rows = logs::list(&book.conn, Some(category), from.as_deref(), to.as_deref(), 100_000)
        .map_err(|e| ToolError::Failed(e.to_string()))?;
    let cat = logs::norm_category(category);
    if rows.is_empty() {
        return Err(invalid(format!("nothing logged for {cat} {words}, so there is nothing to chart")));
    }
    let unit = rows[0].unit.clone();
    let level = matches!(unit.as_str(), "kg" | "lb" | "bpm" | "%") || cat == "weight";
    let bucket = |day: &str| -> String {
        match by {
            "week" => {
                let n = day_number(day).unwrap_or(0);
                day_string(n - (n + 3).rem_euclid(7))
            }
            "month" => format!("{}-01", &day[..7]),
            _ => day.to_string(),
        }
    };
    // rows come newest first; keep sums, and the newest value for a level
    let mut sums: BTreeMap<String, f64> = BTreeMap::new();
    let mut latest: BTreeMap<String, f64> = BTreeMap::new();
    for r in &rows {
        let b = bucket(&r.day);
        *sums.entry(b.clone()).or_insert(0.0) += r.amount;
        latest.entry(b).or_insert(r.amount);
    }
    let first = from.clone().unwrap_or_else(|| rows.last().map(|r| r.day.clone()).unwrap_or_default());
    let last = to.clone().unwrap_or_else(|| today.clone());
    let mut keys: Vec<String> = Vec::new();
    if level {
        keys = latest.keys().cloned().collect();
    } else {
        let (Some(mut n), Some(end)) = (day_number(&bucket(&first)), day_number(&bucket(&last))) else {
            return Err(invalid("those dates can't be read"));
        };
        while n <= end {
            let k = day_string(n);
            n = match by {
                "week" => n + 7,
                "month" => {
                    let (y, m): (i64, u32) = (k[..4].parse().unwrap_or(1970), k[5..7].parse().unwrap_or(1));
                    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
                    day_number(&format!("{ny:04}-{nm:02}-01")).unwrap_or(n + 31)
                }
                _ => n + 1,
            };
            keys.push(k);
            if keys.len() > chart::MAX_LABELS {
                return Err(invalid(format!(
                    "that is more than {} {by}s; chart it by week or month, or a shorter period",
                    chart::MAX_LABELS
                )));
            }
        }
    }
    let labels: Vec<String> = keys
        .iter()
        .map(|k| match by {
            "month" => format!("{} {}", month_word(&k[5..7]), &k[2..4]),
            _ => day_label(k),
        })
        .collect();
    let values: Vec<f64> = keys
        .iter()
        .map(|k| if level { latest.get(k).copied().unwrap_or(0.0) } else { sums.get(k).copied().unwrap_or(0.0) })
        .collect();
    let name = if unit.is_empty() { cat.clone() } else { format!("{cat} ({unit})") };
    let title = if title.trim().is_empty() { format!("{cat} by {by}, {words}") } else { title.to_string() };
    let kind = kind.unwrap_or(if level { ChartKind::Line } else { ChartKind::Bar });
    Ok(ChartSpec { title, labels, series: vec![Series { name, values }], kind })
}

#[async_trait]
impl Tool for MakeChartTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: TOOL.to_string(),
            description: "Draw a chart and send it with the reply: bar, line or pie. Give title, labels and series ([{name, values}], one value per label), or log ({category, by: day|week|month, period}) to chart one of his personal logs. file: png (default, a picture), xlsx (a spreadsheet with a real chart over its cells) or pptx (a slide with the chart; content adds more slides, '# Title' then '- bullet' lines). The exact figures come back as a caption to say in the reply.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": {"type": "string"},
                    "kind": {"type": "string", "enum": ["bar", "line", "pie"]},
                    "labels": {"type": "array", "items": {"type": "string"}},
                    "series": {"type": "array", "items": {"type": "object", "properties": {"name": {"type": "string"}, "values": {"type": "array", "items": {"type": "number"}}}}},
                    "log": {"type": "object", "properties": {"category": {"type": "string"}, "by": {"type": "string"}, "period": {"type": "string"}, "from": {"type": "string"}, "to": {"type": "string"}}},
                    "file": {"type": "string", "enum": ["png", "xlsx", "pptx"]},
                    "filename": {"type": "string"},
                    "content": {"type": "string"}
                }
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let kind_word = str_arg(&args, "kind");
        let kind =
            ChartKind::parse(kind_word).ok_or_else(|| invalid(format!("kind {kind_word:?}: use bar, line or pie")))?;
        let spec = match args.get("log").filter(|v| v.is_object()) {
            Some(log) => spec_from_log(
                self.store.as_ref(),
                &self.tz,
                self.clock.now_unix(),
                log,
                (!kind_word.is_empty()).then_some(kind),
                str_arg(&args, "title"),
            )?,
            None => spec_from_args(&args, kind)?,
        };
        spec.check().map_err(invalid)?;
        let stem = {
            let given = str_arg(&args, "filename");
            let raw = if given.is_empty() { spec.title.as_str() } else { given };
            let raw =
                std::path::Path::new(raw).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let s = photo_pdf::slug(&raw);
            if s.is_empty() {
                "chart".to_string()
            } else {
                s
            }
        };
        std::fs::create_dir_all(&ctx.work_dir).map_err(|e| ToolError::Failed(e.to_string()))?;
        let (w, h) = (chart::DEFAULT_W, chart::DEFAULT_H);
        let file = match str_arg(&args, "file").to_ascii_lowercase().as_str() {
            "" | "png" | "image" | "picture" => "png",
            "xlsx" | "excel" | "sheet" | "spreadsheet" => "xlsx",
            "pptx" | "slides" | "deck" | "powerpoint" => "pptx",
            other => return Err(invalid(format!("file {other:?}: use png, xlsx or pptx"))),
        };
        let path = ctx.work_dir.join(format!("{stem}.{file}"));
        let what = match file {
            "xlsx" => {
                let sheet = if spec.title.trim().is_empty() { "Chart" } else { spec.title.trim() };
                sheetwrite::write_xlsx_with_chart(&path, sheet, &spec).map_err(ToolError::Failed)?;
                format!("a spreadsheet with a native {} chart over its cells", spec.kind.word())
            }
            "pptx" => {
                let png = chart::render_png(&spec, w, h).map_err(ToolError::Failed)?;
                let mut slides = vec![slidewrite::Slide { title: spec.title.clone(), bullets: Vec::new() }];
                slides.extend(slidewrite::slides_from_text(str_arg(&args, "content")));
                let pic = slidewrite::SlidePicture { slide: 0, png, width: w, height: h };
                let bytes = slidewrite::pptx_with_pictures(&slides, &[pic]).map_err(ToolError::Failed)?;
                stick_media::zip_pure::write_bytes_atomic(&path, &bytes).map_err(ToolError::Failed)?;
                format!("a deck with the {} chart on its first slide", spec.kind.word())
            }
            _ => {
                let png = chart::render_png(&spec, w, h).map_err(ToolError::Failed)?;
                stick_media::zip_pure::write_bytes_atomic(&path, &png).map_err(ToolError::Failed)?;
                format!("a {w}x{h} {} chart", spec.kind.word())
            }
        };
        record_produced_file(ctx, &path);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Ok(ToolOutput::ok(format!(
            "Wrote {name}, {what}. It is sent to the owner with your reply.\nCaption (the figures, since the picture's letters are small):\n{}",
            spec.caption()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn series_come_from_lists_or_one_values_list() {
        let a = json!({"title": "Spend", "labels": ["Oct", "Nov"], "series": [{"name": "food", "values": [10, "20"]}]});
        let s = spec_from_args(&a, ChartKind::Bar).unwrap();
        assert_eq!(s.series[0].values, vec![10.0, 20.0]);
        let b = json!({"labels": ["a", "b"], "values": [1.5, 2]});
        assert_eq!(spec_from_args(&b, ChartKind::Pie).unwrap().series[0].values, vec![1.5, 2.0]);
        let bad = json!({"labels": ["a"], "values": ["x"]});
        assert!(spec_from_args(&bad, ChartKind::Bar).is_err());
        assert_eq!(day_label("2027-01-02"), "2 Jan");
    }
}
