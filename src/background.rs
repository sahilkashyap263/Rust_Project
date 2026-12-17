// Lightweight, conservative background removal.
//
// Supports:
// - Border-connected near-black backgrounds.
// - Border-connected light checkerboard backgrounds.
// - Optional video-only border-connected, nearly uniform light backgrounds (for example white MP4 backgrounds).
// - Existing alpha transparency is preserved.
// - CPU-only processing; no AI, ONNX, FFmpeg, or background workers.
//
// Important: This is approximate color-key removal. It cannot perfectly
// distinguish foreground pixels that have the same colors as the background.

use std::collections::VecDeque;

// Checkerboard detection
const MIN_NEUTRAL_CHANNEL: i16 = 165;
const MAX_NEUTRAL_SPREAD: i16 = 22;
const BORDER_TOLERANCE: i16 = 13;
const PIXEL_TOLERANCE: i16 = 12;
const MIN_TONE_DIFFERENCE: i16 = 24;

// Uniform light background detection. This is intentionally limited to
// near-white/very-light neutral colors and requires a strong border majority.
const MIN_SOLID_LIGHT_CHANNEL: u8 = 225;
const MIN_SOLID_LIGHT_BORDER_RATIO_PERCENT: usize = 60;

// Black background detection.
// Kept deliberately strict to protect dark character details.
const MAX_BLACK_CHANNEL: u8 = 12;
const MIN_BLACK_BORDER_RATIO_PERCENT: usize = 60;

/// Reusable memory for repeated video-frame processing.
///
/// Keep one workspace alive while a video is playing. This reuses the candidate
/// mask, visited mask, border samples, and flood-fill queue between frames.
#[derive(Default)]
pub struct BackgroundWorkspace {
    candidate: Vec<bool>,
    seen: Vec<bool>,
    border: Vec<u8>,
    queue: VecDeque<usize>,
}

impl BackgroundWorkspace {
    fn prepare(&mut self, count: usize) {
        self.candidate.resize(count, false);
        self.seen.resize(count, false);
        self.border.clear();
    }
}

/// Backwards-compatible entry point for still images.
///
/// Still-image entry point. Video playback uses the video-specific workspace function
/// to add conservative near-white background detection without changing image behaviour.
pub fn remove_light_checkerboard_bgra(pixels: &mut [u8], width: u32, height: u32) {
    let mut workspace = BackgroundWorkspace::default();
    remove_light_checkerboard_bgra_with_workspace(pixels, width, height, &mut workspace);
}

/// Removes supported border-connected backgrounds using caller-owned reusable memory.
pub fn remove_light_checkerboard_bgra_with_workspace(
    pixels: &mut [u8],
    width: u32,
    height: u32,
    workspace: &mut BackgroundWorkspace,
) {
    remove_backgrounds_internal(pixels, width, height, workspace, false);
}

/// Video-specific variant. In addition to the original black/checkerboard
/// detection, it removes border-connected near-white backgrounds. Keeping this
/// separate means still-image behaviour remains unchanged.
pub fn remove_video_background_bgra_with_workspace(
    pixels: &mut [u8],
    width: u32,
    height: u32,
    workspace: &mut BackgroundWorkspace,
) {
    remove_backgrounds_internal(pixels, width, height, workspace, true);
}

fn remove_backgrounds_internal(
    pixels: &mut [u8],
    width: u32,
    height: u32,
    workspace: &mut BackgroundWorkspace,
    remove_uniform_light: bool,
) {
    let w = width as usize;
    let h = height as usize;

    if w < 3 || h < 3 {
        return;
    }

    let Some(count) = w.checked_mul(h) else {
        return;
    };

    if count.checked_mul(4) != Some(pixels.len()) {
        return;
    }

    workspace.prepare(count);

    // First, try removing a solid near-black background.
    remove_black_background(pixels, w, h, count, workspace);

    // Then remove a light checkerboard if one is present.
    remove_checkerboard_background(pixels, w, h, count, workspace);

    // Only video enables the additional solid near-white pass. Still-image
    // behaviour remains exactly on the original black/checkerboard rules.
    if remove_uniform_light {
        remove_uniform_light_background(pixels, w, h, count, workspace);
    }
}

fn remove_black_background(
    pixels: &mut [u8],
    w: usize,
    h: usize,
    count: usize,
    workspace: &mut BackgroundWorkspace,
) {
    let candidate = &mut workspace.candidate[..count];
    candidate.fill(false);

    let mut border_total = 0usize;
    let mut black_border = 0usize;
    let mut non_black_content = 0usize;

    // Build a strict near-black candidate mask.
    for (i, is_candidate) in candidate.iter_mut().enumerate() {
        let p = i * 4;

        let b = pixels[p];
        let g = pixels[p + 1];
        let r = pixels[p + 2];
        let a = pixels[p + 3];

        let is_black =
            a >= 245 && r <= MAX_BLACK_CHANNEL && g <= MAX_BLACK_CHANNEL && b <= MAX_BLACK_CHANNEL;

        *is_candidate = is_black;

        if !is_black && a >= 245 {
            non_black_content += 1;
        }

        let x = i % w;
        let y = i / w;

        if x == 0 || x == w - 1 || y == 0 || y == h - 1 {
            border_total += 1;
            if is_black {
                black_border += 1;
            }
        }
    }

    if border_total == 0 || non_black_content == 0 {
        return;
    }

    // Only activate when most of the outer border is near-black.
    if black_border * 100 < border_total * MIN_BLACK_BORDER_RATIO_PERCENT {
        return;
    }

    flood_fill(
        candidate,
        w,
        h,
        &mut workspace.seen[..count],
        &mut workspace.queue,
    );

    for i in 0..count {
        if workspace.seen[i] {
            pixels[i * 4..i * 4 + 4].fill(0);
        }
    }
}

fn remove_checkerboard_background(
    pixels: &mut [u8],
    w: usize,
    h: usize,
    count: usize,
    workspace: &mut BackgroundWorkspace,
) {
    let border = &mut workspace.border;
    border.clear();
    let step = ((w + h) / 512).max(1);

    // Sample the outer border.
    for x in (0..w).step_by(step) {
        if let Some(value) = neutral_luma(pixels, x) {
            border.push(value);
        }

        let bottom = (h - 1) * w + x;
        if let Some(value) = neutral_luma(pixels, bottom) {
            border.push(value);
        }
    }

    for y in (0..h).step_by(step) {
        if let Some(value) = neutral_luma(pixels, y * w) {
            border.push(value);
        }

        let right = y * w + (w - 1);
        if let Some(value) = neutral_luma(pixels, right) {
            border.push(value);
        }
    }

    if border.len() < 16 {
        return;
    }

    border.sort_unstable();

    let low = border[border.len() / 10] as i16;
    let high = border[(border.len() * 9) / 10] as i16;

    // A nearly uniform background is handled by the separate solid-light pass.
    if high - low < MIN_TONE_DIFFERENCE {
        return;
    }

    let low_count = border
        .iter()
        .filter(|&&v| (i16::from(v) - low).abs() <= BORDER_TOLERANCE)
        .count();

    let high_count = border
        .iter()
        .filter(|&&v| (i16::from(v) - high).abs() <= BORDER_TOLERANCE)
        .count();

    let required = (border.len() / 10).max(3);
    if low_count < required || high_count < required {
        return;
    }

    let candidate = &mut workspace.candidate[..count];
    candidate.fill(false);

    for (i, is_candidate) in candidate.iter_mut().enumerate() {
        if let Some(luma) = neutral_luma(pixels, i) {
            let value = i16::from(luma);
            *is_candidate =
                (value - low).abs() <= PIXEL_TOLERANCE || (value - high).abs() <= PIXEL_TOLERANCE;
        }
    }

    flood_fill(
        candidate,
        w,
        h,
        &mut workspace.seen[..count],
        &mut workspace.queue,
    );

    for i in 0..count {
        if workspace.seen[i] {
            pixels[i * 4..i * 4 + 4].fill(0);
        }
    }
}

fn remove_uniform_light_background(
    pixels: &mut [u8],
    w: usize,
    h: usize,
    count: usize,
    workspace: &mut BackgroundWorkspace,
) {
    let candidate = &mut workspace.candidate[..count];
    candidate.fill(false);

    let mut border_total = 0usize;
    let mut light_border = 0usize;
    let mut non_background_content = 0usize;

    for (i, is_candidate) in candidate.iter_mut().enumerate() {
        let p = i * 4;
        let b = pixels[p];
        let g = pixels[p + 1];
        let r = pixels[p + 2];
        let a = pixels[p + 3];

        let darkest = r.min(g).min(b);
        let brightest = r.max(g).max(b);
        let is_light = a >= 245
            && darkest >= MIN_SOLID_LIGHT_CHANNEL
            && brightest - darkest <= MAX_NEUTRAL_SPREAD as u8;

        *is_candidate = is_light;

        if a >= 245 && !is_light {
            non_background_content += 1;
        }

        let x = i % w;
        let y = i / w;
        if x == 0 || x == w - 1 || y == 0 || y == h - 1 {
            border_total += 1;
            if is_light {
                light_border += 1;
            }
        }
    }

    if border_total == 0 || non_background_content == 0 {
        return;
    }

    if light_border * 100 < border_total * MIN_SOLID_LIGHT_BORDER_RATIO_PERCENT {
        return;
    }

    flood_fill(
        candidate,
        w,
        h,
        &mut workspace.seen[..count],
        &mut workspace.queue,
    );

    for i in 0..count {
        if workspace.seen[i] {
            pixels[i * 4..i * 4 + 4].fill(0);
        }
    }
}

// Four-directional flood fill from the image border.
// The caller owns the buffers so their allocations can be reused between frames.
fn flood_fill(
    candidate: &[bool],
    w: usize,
    h: usize,
    seen: &mut [bool],
    queue: &mut VecDeque<usize>,
) {
    seen.fill(false);
    queue.clear();

    for x in 0..w {
        enqueue(x, candidate, seen, queue);
        enqueue((h - 1) * w + x, candidate, seen, queue);
    }

    for y in 0..h {
        enqueue(y * w, candidate, seen, queue);
        enqueue(y * w + (w - 1), candidate, seen, queue);
    }

    while let Some(index) = queue.pop_front() {
        let x = index % w;
        let y = index / w;

        if x > 0 {
            enqueue(index - 1, candidate, seen, queue);
        }
        if x + 1 < w {
            enqueue(index + 1, candidate, seen, queue);
        }
        if y > 0 {
            enqueue(index - w, candidate, seen, queue);
        }
        if y + 1 < h {
            enqueue(index + w, candidate, seen, queue);
        }
    }
}

fn enqueue(index: usize, candidate: &[bool], seen: &mut [bool], queue: &mut VecDeque<usize>) {
    if candidate[index] && !seen[index] {
        seen[index] = true;
        queue.push_back(index);
    }
}

/// Returns brightness for a nearly opaque, neutral-colored BGRA pixel.
fn neutral_luma(pixels: &[u8], index: usize) -> Option<u8> {
    let p = index * 4;

    let blue = i16::from(pixels[p]);
    let green = i16::from(pixels[p + 1]);
    let red = i16::from(pixels[p + 2]);
    let alpha = pixels[p + 3];

    if alpha < 245 {
        return None;
    }

    let darkest = red.min(green).min(blue);
    let brightest = red.max(green).max(blue);

    if darkest < MIN_NEUTRAL_CHANNEL || brightest - darkest > MAX_NEUTRAL_SPREAD {
        return None;
    }

    Some(((red + green + blue) / 3) as u8)
}

#[cfg(test)]
mod tests {
    use super::{
        remove_light_checkerboard_bgra, remove_video_background_bgra_with_workspace,
        BackgroundWorkspace,
    };

    #[test]
    fn removes_border_connected_checkerboard() {
        let light = [253, 253, 253, 255];
        let gray = [203, 203, 203, 255];
        let subject = [40, 150, 210, 255];

        let mut pixels = Vec::new();
        for y in 0..8 {
            for x in 0..8 {
                let pixel = if (x + y) % 2 == 0 { light } else { gray };
                pixels.extend_from_slice(&pixel);
            }
        }

        let center = (3 * 8 + 3) * 4;
        pixels[center..center + 4].copy_from_slice(&subject);

        remove_light_checkerboard_bgra(&mut pixels, 8, 8);

        assert_eq!(&pixels[0..4], &[0, 0, 0, 0]);
        assert_eq!(&pixels[center..center + 4], &subject);
    }

    #[test]
    fn removes_border_connected_black_background() {
        let black = [0, 0, 0, 255];
        let subject = [40, 150, 210, 255];

        let mut pixels = Vec::new();
        for y in 0..8 {
            for x in 0..8 {
                let pixel = if (2..=5).contains(&x) && (2..=5).contains(&y) {
                    subject
                } else {
                    black
                };
                pixels.extend_from_slice(&pixel);
            }
        }

        remove_light_checkerboard_bgra(&mut pixels, 8, 8);
        assert_eq!(&pixels[0..4], &[0, 0, 0, 0]);

        let center = (3 * 8 + 3) * 4;
        assert_eq!(&pixels[center..center + 4], &subject);
    }

    #[test]
    fn removes_border_connected_uniform_white_background() {
        let white = [255, 255, 255, 255];
        let subject = [40, 150, 210, 255];
        let mut pixels = Vec::new();

        for y in 0..8 {
            for x in 0..8 {
                let pixel = if (2..=5).contains(&x) && (2..=5).contains(&y) {
                    subject
                } else {
                    white
                };
                pixels.extend_from_slice(&pixel);
            }
        }

        remove_video_background_bgra_with_workspace(
            &mut pixels,
            8,
            8,
            &mut BackgroundWorkspace::default(),
        );
        assert_eq!(&pixels[0..4], &[0, 0, 0, 0]);

        let center = (3 * 8 + 3) * 4;
        assert_eq!(&pixels[center..center + 4], &subject);
    }

    #[test]
    fn preserves_enclosed_black_details() {
        let black = [0, 0, 0, 255];
        let subject = [40, 150, 210, 255];
        let mut pixels = Vec::new();

        for y in 0..8 {
            for x in 0..8 {
                let pixel = if (2..=5).contains(&x) && (2..=5).contains(&y) {
                    if x == 3 && y == 3 {
                        black
                    } else {
                        subject
                    }
                } else {
                    black
                };
                pixels.extend_from_slice(&pixel);
            }
        }

        remove_light_checkerboard_bgra(&mut pixels, 8, 8);
        let center = (3 * 8 + 3) * 4;
        assert_eq!(&pixels[center..center + 4], &black);
    }

    #[test]
    fn preserves_entirely_black_image() {
        let mut pixels = vec![0u8; 8 * 8 * 4];
        for pixel in pixels.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        let original = pixels.clone();

        remove_light_checkerboard_bgra(&mut pixels, 8, 8);
        assert_eq!(pixels, original);
    }

    #[test]
    fn preserves_uniform_white_image() {
        let mut pixels = vec![255u8; 8 * 8 * 4];
        for pixel in pixels.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        let original = pixels.clone();

        remove_light_checkerboard_bgra(&mut pixels, 8, 8);
        assert_eq!(pixels, original);
    }

    #[test]
    fn still_image_entry_point_does_not_remove_solid_white_background() {
        let white = [255, 255, 255, 255];
        let subject = [40, 150, 210, 255];
        let mut pixels = Vec::new();

        for y in 0..8 {
            for x in 0..8 {
                let pixel = if (2..=5).contains(&x) && (2..=5).contains(&y) {
                    subject
                } else {
                    white
                };
                pixels.extend_from_slice(&pixel);
            }
        }

        let original = pixels.clone();
        remove_light_checkerboard_bgra(&mut pixels, 8, 8);
        assert_eq!(pixels, original);
    }

    #[test]
    fn preserves_uniform_background() {
        let mut pixels = vec![240u8; 8 * 8 * 4];
        for pixel in pixels.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        let original = pixels.clone();

        remove_light_checkerboard_bgra(&mut pixels, 8, 8);
        assert_eq!(pixels, original);
    }

    #[test]
    fn preserves_transparent_pixels() {
        let mut pixels = vec![0u8; 8 * 8 * 4];
        let original = pixels.clone();

        remove_light_checkerboard_bgra(&mut pixels, 8, 8);
        assert_eq!(pixels, original);
    }

    #[test]
    fn reuses_workspace_for_multiple_frames() {
        let mut workspace = BackgroundWorkspace::default();
        let subject = [40, 150, 210, 255];

        for _ in 0..3 {
            let mut pixels = Vec::new();
            for y in 0..8 {
                for x in 0..8 {
                    let pixel = if (2..=5).contains(&x) && (2..=5).contains(&y) {
                        subject
                    } else {
                        [255, 255, 255, 255]
                    };
                    pixels.extend_from_slice(&pixel);
                }
            }

            remove_video_background_bgra_with_workspace(&mut pixels, 8, 8, &mut workspace);
            assert_eq!(&pixels[0..4], &[0, 0, 0, 0]);
            assert_eq!(&pixels[(3 * 8 + 3) * 4..(3 * 8 + 3) * 4 + 4], &subject);
        }
    }
}
