//! Times writes into and reads from a KMS dumb buffer (scan-out memory),
//! which decides whether the compositor may render straight into it.
//!
//! `cargo run --release -p crystal-comp --example scanout_bench [/dev/dri/cardN]`
use crystal_sys::drm::Card;
use std::path::PathBuf;
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .map_or_else(|| PathBuf::from("/dev/dri/card1"), PathBuf::from);
    let card = Card::open(&path)?;
    let (w, h) = (1920usize, 1080usize);
    let mut fb = card.create_framebuffer(w as u32, h as u32)?;
    let pitch = fb.pitch() as usize;
    let source: Vec<u32> = (0..w * h).map(|i| i as u32 | 0xff00_0000).collect();
    let rounds = 20;
    let started = Instant::now();
    for _ in 0..rounds {
        let bytes = fb.bytes_mut();
        for y in 0..h {
            let row = &source[y * w..y * w + w];
            let target = &mut bytes[y * pitch..y * pitch + w * 4];
            for (t, p) in target.chunks_exact_mut(4).zip(row) {
                t.copy_from_slice(&p.to_ne_bytes());
            }
        }
    }
    let copy = started.elapsed().as_secs_f64() * 1000.0 / f64::from(rounds);
    let started = Instant::now();
    let mut sum = 0u64;
    for _ in 0..4 {
        let bytes = fb.bytes_mut();
        for chunk in bytes.chunks_exact(8).step_by(1) {
            sum = sum.wrapping_add(u64::from_ne_bytes(chunk.try_into().unwrap()));
        }
    }
    let read = started.elapsed().as_secs_f64() * 1000.0 / 4.0;
    let mut ram = vec![0u32; w * h];
    let started = Instant::now();
    for _ in 0..rounds {
        ram.copy_from_slice(std::hint::black_box(&source));
        std::hint::black_box(&mut ram);
    }
    let ram_copy = started.elapsed().as_secs_f64() * 1000.0 / f64::from(rounds);
    println!("full-frame write to scan-out:     {copy:.2} ms");
    println!("full-frame read from scan-out:    {read:.2} ms (sum {sum})");
    println!("full-frame copy RAM to RAM:       {ram_copy:.2} ms");
    card.destroy_framebuffer(fb);
    Ok(())
}
