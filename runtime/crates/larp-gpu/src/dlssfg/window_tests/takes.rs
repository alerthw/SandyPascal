//! A take of frames on their whole way, from the present of the title's
//! picture to those of the window's, which is there but never shown.

use super::*;
use crate::takes::tests::{TitleSide, empty_folder, no_errors, take};
use serde_json::Value;

/// The colour [`Stage::paint`] gives frame `n`, as the picture has it.
fn painted(n: usize) -> [f64; 3] {
    [(n % 7) as f64 / 7.0 * 255.0, (n % 11) as f64 / 11.0 * 255.0, 127.5]
}

/// The least and the most of each channel in a kept picture.
fn range(data: &[u8], told: &Value) -> [[f64; 2]; 3] {
    assert_eq!(told["kept"], true, "{told}");
    let number = |v: &Value| v.as_u64().unwrap() as usize;
    let [width, height] = [0, 1].map(|i| number(&told["size"][i]));
    let mut range = [[255.0f64, 0.0]; 3];
    for y in 0..height {
        for texel in data[number(&told["at"]) + y * number(&told["pitch"])..][..width * 4].chunks_exact(4) {
            for (range, &value) in range.iter_mut().zip(texel) {
                *range = [range[0].min(f64::from(value)), range[1].max(f64::from(value))];
            }
        }
    }
    range
}

/// Frame generation as the title has it, with a take under way: the pictures
/// in the take are the frame's own and one between it and the frame before,
/// in the order and at the times the window got them.
#[test]
#[ignore = "needs a graphics card, for some seconds; its window is never shown"]
fn a_take_follows_a_frame_to_the_window() {
    let host = crate::host::host().expect("a D3D12 host");
    if let Some(messages) = &host.messages {
        // SAFETY: a live queue.
        unsafe { messages.ClearStoredMessages() };
    }
    let _ = OFFERED[Generator::Mvfg.index()].set(Ok(1));
    ask_generator(Some(4));
    // (One window for both ways: a swap chain that is let go while its last
    // picture stands is against the rules.)
    let mut stage = Stage::with_window(host, false);
    let mut title = TitleSide::new();
    for smooth in [true, false] {
        crate::live::set(Live::Generation, true);
        crate::live::set(Live::Presents, smooth);
        assert_eq!(ask(1), 1, "generation is offered");
        // On a busy PC a frame may come so late that nothing is generated to
        // it. What there is of it is right all the same.
        assert!((0..4).any(|_| all_of_a_take(&mut stage, &mut title, smooth)), "no take had all its pictures");
    }
    crate::live::set(Live::Presents, true);
    assert!(GAVE_UP[Generator::Mvfg.index()].get().is_none(), "{:?}", GAVE_UP[Generator::Mvfg.index()].get());
}

/// Makes a take and looks at each picture in it. Whether it has all.
fn all_of_a_take(stage: &mut Stage, title: &mut TitleSide, smooth: bool) -> bool {
    let folder = empty_folder("whole-way");
    let (lines, data) = take(&folder, (8, 6, 2), |_| {
        // The number the picture is painted by.
        title.frame(stage.ends.len() as u32);
        // As `Host::present` does.
        crate::takes::present();
        stage.frame();
    });
    let _ = std::fs::remove_dir_all(&folder);
    no_errors(stage.title.host);
    println!("{}", lines[0]);
    let of = |what: &str| lines.iter().filter(|l| l["line"] == what).collect::<Vec<_>>();
    let (dispatches, made, windows) = (of("dispatch"), of("generation"), of("window"));
    println!("{} generations and {} window pictures, smooth {smooth}", made.len(), windows.len());
    assert_eq!(dispatches.len(), 8);
    dispatches.iter().for_each(|line| title.check(&data, line));
    let number = |line: &Value| {
        let frame = line["frame"].as_u64().expect("a picture of a frame of the take") as usize;
        dispatches[frame]["frame_ms"].as_f64().unwrap() as usize
    };
    for line in &made {
        assert_eq!((&line["by"], &line["planes_over"]), (&"MVFG".into(), &0.into()));
        assert_eq!(line["render"], serde_json::json!(RENDER));
        for ([least, most], colour) in range(&data, &line["real"]).into_iter().zip(painted(number(line))) {
            assert!((least - colour).abs() <= 1.0 && (most - colour).abs() <= 1.0, "{line}: {least} {most} for {colour}");
        }
    }
    let mut before = 0.0;
    for line in &windows {
        let n = number(line);
        for (channel, [least, most]) in range(&data, &line["picture"]).into_iter().enumerate() {
            let [a, b] = [painted(n - 1)[channel], painted(n)[channel]];
            let [low, high] = if line["kind"] == "own" { [b, b] } else { [a.min(b), a.max(b)] };
            assert!(least >= low - 2.0 && most <= high + 2.0, "{line}: {least} {most} for {low} {high}");
        }
        assert_eq!(line["picture"]["size"], serde_json::json!([480, 270]));
        if let Some(shown) = line["shown_ms"].as_f64() {
            assert!(shown > before, "{line}: in this order");
            before = shown;
        }
    }
    let kinds: Vec<_> = windows.iter().map(|w| w["kind"].as_str().unwrap()).collect();
    let all = made.len() == 7 && kinds == ["generated", "own"].repeat(6) && windows.iter().all(|w| w["shown_ms"].is_number());
    assert!(!all || lines[0]["whole"] == true, "{}", lines[0]);
    all
}
