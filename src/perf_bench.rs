//! Uncapped headless release benchmarks and pixel-equivalence golden checks for ReLib.

use crate::appearance::{ConfigStore, Palette};
use crate::island_peer::{
    IslandRole, IslandSlotState, PeerSlot, PlacementConfig, compute_multi_placement,
};
use crate::motion::Spring;
use crate::notification_history::{HistoryEntry, parse_history_json};
use crate::silk_progress::{SilkBar, SilkFlow, SilkMotion};
use crate::snake_progress::{SnakeBar, SnakeSweep, SnakeWave};
use crate::wayland_blur::{RegionScratch, clamped_rounded_rect_region, rounded_rect_region};
use gtk::cairo::{Context, Format, ImageSurface};
use std::fs;
use std::hint::black_box;
use std::path::Path;
use std::time::Instant;

struct BenchResult {
    name: &'static str,
    iters: usize,
    mean_us: f64,
    median_us: f64,
    p95_us: f64,
    p99_us: f64,
    min_us: f64,
}

#[derive(Default)]
struct DiffResult {
    name: &'static str,
    width: i32,
    height: i32,
    max_channel_diff: u8,
    mean_abs_diff: f64,
    rmse: f64,
    pct_changed: f64,
}

fn summarize_samples(name: &'static str, mut samples_ns: Vec<u128>) -> BenchResult {
    samples_ns.sort_unstable();
    let n = samples_ns.len().max(1);
    let sum_ns: u128 = samples_ns.iter().sum();
    let mean_us = (sum_ns as f64 / n as f64) / 1000.0;
    let median_us = samples_ns[n / 2] as f64 / 1000.0;
    let p95_us = samples_ns[((n * 95) / 100).min(n - 1)] as f64 / 1000.0;
    let p99_us = samples_ns[((n * 99) / 100).min(n - 1)] as f64 / 1000.0;
    let min_us = samples_ns[0] as f64 / 1000.0;
    BenchResult {
        name,
        iters: n,
        mean_us,
        median_us,
        p95_us,
        p99_us,
        min_us,
    }
}

fn run_bench_iters(
    name: &'static str,
    warmup: usize,
    iters: usize,
    mut f: impl FnMut(usize),
) -> BenchResult {
    for i in 0..warmup {
        f(i);
    }
    let mut samples = Vec::with_capacity(iters);
    for i in 0..iters {
        let t0 = Instant::now();
        f(i);
        samples.push(t0.elapsed().as_nanos());
    }
    summarize_samples(name, samples)
}

fn run_bench_batched(
    name: &'static str,
    warmup_batches: usize,
    batches: usize,
    batch_size: usize,
    mut f: impl FnMut(usize),
) -> BenchResult {
    for b in 0..warmup_batches {
        for j in 0..batch_size {
            f(b * batch_size + j);
        }
    }
    let mut samples = Vec::with_capacity(batches);
    for b in 0..batches {
        let t0 = Instant::now();
        for j in 0..batch_size {
            f(b * batch_size + j);
        }
        samples.push(t0.elapsed().as_nanos() / batch_size as u128);
    }
    summarize_samples(name, samples)
}

fn golden_surface(
    name: &'static str,
    surf: &mut ImageSurface,
    diffs: &mut Vec<DiffResult>,
) {
    let Ok(dir) = std::env::var("PERF_GOLDEN_DIR") else {
        return;
    };
    let mode = std::env::var("PERF_GOLDEN_MODE").unwrap_or_default();
    surf.flush();
    let w = surf.width();
    let h = surf.height();
    let stride = surf.stride() as usize;
    let data = surf.data().unwrap();
    let mut packed = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize {
        let row = &data[y * stride..y * stride + (w as usize) * 4];
        packed.extend_from_slice(row);
    }
    let path = Path::new(&dir).join(format!("{name}.raw"));
    if mode == "save" {
        fs::create_dir_all(&dir).unwrap();
        let mut blob = Vec::with_capacity(8 + packed.len());
        blob.extend_from_slice(&w.to_le_bytes());
        blob.extend_from_slice(&h.to_le_bytes());
        blob.extend_from_slice(&packed);
        fs::write(&path, blob).unwrap();
    } else if mode == "compare" {
        let expected = fs::read(&path).unwrap_or_else(|e| panic!("missing golden {}: {e}", path.display()));
        let ew = i32::from_le_bytes(expected[0..4].try_into().unwrap());
        let eh = i32::from_le_bytes(expected[4..8].try_into().unwrap());
        assert_eq!((w, h), (ew, eh), "golden size mismatch for {name}");
        let exp = &expected[8..];
        let mut max_diff = 0u8;
        let mut sum_abs = 0u64;
        let mut sum_sq = 0u64;
        let mut changed_px = 0usize;
        let px_count = (w * h) as usize;
        for p in 0..px_count {
            let base = p * 4;
            let mut px_diff = false;
            for c in 0..4 {
                let d = packed[base + c].abs_diff(exp[base + c]);
                if d > 0 {
                    px_diff = true;
                    max_diff = max_diff.max(d);
                    sum_abs += u64::from(d);
                    sum_sq += u64::from(d) * u64::from(d);
                }
            }
            if px_diff {
                changed_px += 1;
            }
        }
        let channels = (px_count * 4) as f64;
        diffs.push(DiffResult {
            name,
            width: w,
            height: h,
            max_channel_diff: max_diff,
            mean_abs_diff: sum_abs as f64 / channels,
            rmse: (sum_sq as f64 / channels).sqrt(),
            pct_changed: (changed_px as f64 / px_count as f64) * 100.0,
        });
    }
}

#[test]
#[ignore]
fn perf_bench_suite() {
    let mut results = Vec::new();
    let mut diffs = Vec::new();

    // 1. spring_batch_20: 15 settled + 5 active springs
    let mut springs = [Spring::at(0.0); 20];
    results.push(run_bench_batched("spring_batch_20", 10, 200, 250, |step| {
        if step % 120 == 0 {
            for s in &mut springs[..5] {
                s.goal = if s.goal > 50.0 { 0.0 } else { 100.0 };
            }
        }
        let s_slice = black_box(&mut springs);
        let mut any = false;
        for s in s_slice.iter_mut() {
            any |= s.advance_damped(1.0 / 144.0, 24.0, 0.72);
        }
        black_box((any, s_slice[0].value));
    }));

    // 2. snake_bar_determinate
    let palette = Palette::default();
    let surf = ImageSurface::create(Format::ARgb32, 420, 48).unwrap();
    results.push(run_bench_iters("snake_bar_determinate", 50, 2000, |i| {
        let cr = Context::new(&surf).unwrap();
        cr.set_operator(gtk::cairo::Operator::Source);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.0);
        cr.paint().unwrap();
        cr.set_operator(gtk::cairo::Operator::Over);
        let prog = Some(0.15 + 0.7 * ((i % 100) as f64 / 100.0));
        let bar = SnakeBar {
            x: 10.0,
            center_y: 24.0,
            width: 400.0,
            progress: prog,
            expansion: 1.0,
            wave: SnakeWave::new(1.0, 1.0, prog, 400.0),
            phase: (i as f64) * 0.05,
            accent: palette.accent_apps,
            track: palette.text_suggestion,
            high_contrast: false,
            opacity: 1.0,
        };
        bar.draw(&cr).unwrap();
    }));
    {
        let mut gsurf = ImageSurface::create(Format::ARgb32, 420, 48).unwrap();
        {
            let cr = Context::new(&gsurf).unwrap();
            let bar = SnakeBar {
                x: 10.0,
                center_y: 24.0,
                width: 400.0,
                progress: Some(0.62),
                expansion: 1.0,
                wave: SnakeWave::new(1.0, 1.0, Some(0.62), 400.0),
                phase: 0.75,
                accent: palette.accent_apps,
                track: palette.text_suggestion,
                high_contrast: false,
                opacity: 1.0,
            };
            bar.draw(&cr).unwrap();
        }
        golden_surface("snake_bar_determinate", &mut gsurf, &mut diffs);
    }

    // 3. snake_bar_indeterminate
    results.push(run_bench_iters("snake_bar_indeterminate", 50, 2000, |i| {
        let cr = Context::new(&surf).unwrap();
        cr.set_operator(gtk::cairo::Operator::Source);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.0);
        cr.paint().unwrap();
        cr.set_operator(gtk::cairo::Operator::Over);
        let mut sweep = SnakeSweep::default();
        sweep.advance((i % 180) as f64 * 0.01, true);
        let bar = SnakeBar {
            x: 10.0,
            center_y: 24.0,
            width: 400.0,
            progress: None,
            expansion: 1.0,
            wave: SnakeWave::new(1.0, 1.0, None, 400.0),
            phase: 0.0,
            accent: palette.accent_wifi,
            track: palette.text_suggestion,
            high_contrast: false,
            opacity: 1.0,
        };
        bar.draw_indeterminate(&cr, &sweep).unwrap();
    }));
    {
        let mut gsurf = ImageSurface::create(Format::ARgb32, 420, 48).unwrap();
        {
            let cr = Context::new(&gsurf).unwrap();
            let mut sweep = SnakeSweep::default();
            sweep.advance(0.25, true);
            let bar = SnakeBar {
                x: 10.0,
                center_y: 24.0,
                width: 400.0,
                progress: None,
                expansion: 1.0,
                wave: SnakeWave::new(1.0, 1.0, None, 400.0),
                phase: 0.0,
                accent: palette.accent_wifi,
                track: palette.text_suggestion,
                high_contrast: false,
                opacity: 1.0,
            };
            bar.draw_indeterminate(&cr, &sweep).unwrap();
        }
        golden_surface("snake_bar_indeterminate", &mut gsurf, &mut diffs);
    }

    // Silk at the same size, with a known and an unknown total.
    let silk = SilkBar {
        x: 10.0,
        center_y: 24.0,
        width: 400.0,
        height: 6.0,
        accent: palette.accent_apps,
        accent_opacity: 0.90,
        track: palette.text_suggestion,
        track_opacity: 0.16,
        opacity: 1.0,
    };
    for (name, progress) in [
        ("silk_bar_determinate", Some(0.62)),
        ("silk_bar_indeterminate", None),
    ] {
        let mut motion = SilkMotion::default();
        motion.retarget(progress, SilkFlow::Running, false);
        motion.advance(1.0);
        let mut gsurf = ImageSurface::create(Format::ARgb32, 420, 48).unwrap();
        silk.draw(&Context::new(&gsurf).unwrap(), &motion).unwrap();
        golden_surface(name, &mut gsurf, &mut diffs);
        results.push(run_bench_iters(name, 50, 2000, |_| {
            let cr = Context::new(&surf).unwrap();
            cr.set_operator(gtk::cairo::Operator::Source);
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.0);
            cr.paint().unwrap();
            cr.set_operator(gtk::cairo::Operator::Over);
            motion.advance(1.0 / 144.0);
            silk.draw(&cr, &motion).unwrap();
        }));
    }

    // 4. blur_rounded_rect (Region vs Scratch)
    results.push(run_bench_iters("blur_rounded_rect_region", 100, 5000, |i| {
        let w = 220.0 + (i % 150) as f64;
        let r = clamped_rounded_rect_region(620.0, 42.0, w, 50.0, 25.0, 1240);
        black_box(r.num_rectangles());
    }));
    let mut scratch = RegionScratch::new();
    results.push(run_bench_iters("blur_rounded_rect_scratch", 100, 5000, |i| {
        let w = 220.0 + (i % 150) as f64;
        scratch.fill_clamped_rounded_rect(620.0, 42.0, w, 50.0, 25.0, 1240);
        black_box(scratch.rectangles().len());
    }));
    results.push(run_bench_iters("blur_rounded_rect_unclamped", 100, 5000, |i| {
        let w = 320.0 + (i % 100) as f64;
        let r = rounded_rect_region(960.0, 540.0, w, 420.0, 26.0);
        black_box(r.num_rectangles());
    }));

    // 5. config_load_startup
    let tmp_dir = std::env::temp_dir().join(format!("relib-bench-cfg-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(tmp_dir.join("themes")).unwrap();
    fs::write(
        tmp_dir.join("reko.json"),
        r##"{"appearance":{"animations":true,"translucency":70,"blur":true,"scale":1.0},"colors":{"theme":"default","ring":{"top":"#422614","mid":"#26160d","bottom":"#2e1a0f","rim_top":"#ffd19e","rim_bottom":"#f59447","divider":"#ffd6ad","shadow":"#030100"},"capsule":{"top":"#362114","bottom":"#21130d","border":"#ffd1a8"},"text":{"primary":"#fff7f0","capsule":"#fff5eb","suggestion":"#d7b9a4","shadow":"#090402"},"accents":{"files":"#f59b42","apps":"#ff7744","windows":"#f25c54","wifi":"#3ec6d6","bluetooth":"#5a9eff","notifications":"#b388ff","clipboard":"#ff8a65","custom":"#ffd180","action":"#8ee068"}}}"##,
    )
    .unwrap();
    for t in 0..5 {
        fs::write(
            tmp_dir.join("themes").join(format!("custom_{t}.json")),
            r##"{"name":"Custom Theme","ring":{"top":"#112233","mid":"#112233","bottom":"#112233","rim_top":"#ffffff","rim_bottom":"#8899aa","divider":"#334455","shadow":"#000000"},"capsule":{"top":"#223344","bottom":"#112233","border":"#556677"},"text":{"primary":"#ffffff","capsule":"#ffffff","suggestion":"#aaaaaa","shadow":"#000000"},"accents":{"files":"#11aa22","apps":"#22bb33","windows":"#cc3322","wifi":"#2299aa","bluetooth":"#3366cc","notifications":"#8855cc","clipboard":"#cc6633","custom":"#aa8822","action":"#44aa44"}}"##,
        )
        .unwrap();
    }
    let store = ConfigStore::from_dir(tmp_dir.clone());
    results.push(run_bench_iters("config_load_startup", 20, 500, |_| {
        let cfg = store.load_config().unwrap();
        black_box(cfg.1.ring_top);
    }));
    let _ = fs::remove_dir_all(&tmp_dir);

    // 6. island_peer_multi_placement
    let peers = [
        PeerSlot {
            role: IslandRole::Janodi,
            state: IslandSlotState {
                visible: true,
                shown_at_us: 100,
                target_width: 310.0,
                minimized: false,
            },
        },
        PeerSlot {
            role: IslandRole::Reisland,
            state: IslandSlotState {
                visible: true,
                shown_at_us: 200,
                target_width: 416.0,
                minimized: false,
            },
        },
    ];
    let own = IslandSlotState {
        visible: true,
        shown_at_us: 150,
        target_width: 280.0,
        minimized: false,
    };
    let cfg = PlacementConfig::for_role(IslandRole::Jamewi, 600.0);
    results.push(run_bench_batched(
        "island_peer_multi_placement",
        10,
        200,
        250,
        |i| {
            let mut o = own;
            o.target_width = 240.0 + (i % 120) as f64;
            let p = compute_multi_placement(IslandRole::Jamewi, o, &peers, cfg);
            black_box(p.x_offset);
        },
    ));

    // 7. notification_history_parse_summary
    let entries: Vec<HistoryEntry> = (0..100)
        .map(|i| HistoryEntry {
            id: i,
            revision: 1,
            app: format!("App {i}"),
            summary: format!("Notification summary number {i} with extra text"),
            body: "Long multi-line notification body with\nnewlines and   spaces   that needs collapsing and truncation cleanly.".repeat(3),
            urgency: crate::notification_history::NotificationUrgency::Normal,
            critical: i % 10 == 0,
            timestamp_ms: 1_796_045_528_123,
            age_secs: 42 + i as u64,
            active: false,
            app_icon: "dialog-information".into(),
            desktop_entry: Some("firefox".into()),
            icon_path: None,
        })
        .collect();
    let hist_json = serde_json::to_string(&entries).unwrap();
    results.push(run_bench_iters("notification_history_parse_summary", 20, 500, |_| {
        let parsed = parse_history_json(&hist_json).unwrap();
        let mut total_len = 0usize;
        for e in &parsed {
            total_len += e.display_label().len() + e.detail().len();
            if e.matches_query("notification body") {
                total_len += 1;
            }
        }
        black_box(total_len);
    }));

    // Print + serialize JSON
    let mut json = String::from("{\n  \"project\": \"ReLib\",\n  \"benchmarks\": [\n");
    for (idx, r) in results.iter().enumerate() {
        let fps_med = if r.median_us > 0.0 { 1_000_000.0 / r.median_us } else { 0.0 };
        println!(
            "BENCH ReLib {} iters={} mean={:.2}us median={:.2}us p95={:.2}us p99={:.2}us fps_med={:.1}",
            r.name, r.iters, r.mean_us, r.median_us, r.p95_us, r.p99_us, fps_med
        );
        if idx > 0 {
            json.push_str(",\n");
        }
        json.push_str(&format!(
            "    {{\"name\":\"{}\",\"iters\":{},\"mean_us\":{:.3},\"median_us\":{:.3},\"p95_us\":{:.3},\"p99_us\":{:.3},\"min_us\":{:.3}}}",
            r.name, r.iters, r.mean_us, r.median_us, r.p95_us, r.p99_us, r.min_us
        ));
    }
    json.push_str("\n  ],\n  \"golden_diffs\": [\n");
    for (idx, d) in diffs.iter().enumerate() {
        println!(
            "GOLDEN ReLib {} {}x{} max_diff={} mean_abs={:.4} rmse={:.4} pct_changed={:.3}%",
            d.name, d.width, d.height, d.max_channel_diff, d.mean_abs_diff, d.rmse, d.pct_changed
        );
        if idx > 0 {
            json.push_str(",\n");
        }
        json.push_str(&format!(
            "    {{\"name\":\"{}\",\"width\":{},\"height\":{},\"max_channel_diff\":{},\"mean_abs_diff\":{:.6},\"rmse\":{:.6},\"pct_changed\":{:.4}}}",
            d.name, d.width, d.height, d.max_channel_diff, d.mean_abs_diff, d.rmse, d.pct_changed
        ));
    }
    json.push_str("\n  ]\n}\n");

    if let Ok(out) = std::env::var("PERF_BENCH_OUT") {
        if let Some(parent) = Path::new(&out).parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&out, json).unwrap();
    }
}
