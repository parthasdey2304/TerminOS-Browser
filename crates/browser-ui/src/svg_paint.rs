//! Pure-Rust inline SVG `<path d="...">` parser and even-odd anti-aliased rasterizer
//! so brand marks (e.g., GitHub Octocat logo) render crisply via cached GPU `TextureHandle`.

use egui::{Color32, ColorImage, Context, Pos2, TextureHandle, TextureOptions};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

pub fn svg_cache_key(vb_w: f32, vb_h: f32, paths: &[String], color: Color32) -> u64 {
    let mut h = DefaultHasher::new();
    vb_w.to_bits().hash(&mut h);
    vb_h.to_bits().hash(&mut h);
    paths.hash(&mut h);
    color.to_array().hash(&mut h);
    h.finish()
}

pub fn rasterize_svg_texture(
    ctx: &Context,
    cache_key: u64,
    vb_w: f32,
    vb_h: f32,
    paths: &[String],
    color: Color32,
    target_w: f32,
    target_h: f32,
) -> Option<TextureHandle> {
    // 2x supersampling for crisp anti-aliased edges on desktop/HiDPI displays
    let pw = ((target_w * 2.0).round() as usize).clamp(24, 256);
    let ph = ((target_h * 2.0).round() as usize).clamp(24, 256);
    let sx = (pw as f32) / vb_w.max(1.0);
    let sy = (ph as f32) / vb_h.max(1.0);

    let mut subpaths: Vec<Vec<Pos2>> = Vec::new();
    for d in paths {
        parse_svg_path_into_polygons(d, &mut subpaths);
    }
    if subpaths.is_empty() {
        return None;
    }

    // Scale subpaths into supersampled pixel space
    for poly in &mut subpaths {
        for p in poly {
            p.x *= sx;
            p.y *= sy;
        }
    }

    let mut pixels = vec![0u8; pw * ph * 4];
    let mut crossings: Vec<f32> = Vec::with_capacity(32);

    for y in 0..ph {
        let py = y as f32 + 0.5;
        crossings.clear();
        for poly in &subpaths {
            if poly.len() < 2 {
                continue;
            }
            for i in 0..poly.len() {
                let a = poly[i];
                let b = poly[(i + 1) % poly.len()];
                if (a.y <= py && b.y > py) || (b.y <= py && a.y > py) {
                    let t = (py - a.y) / (b.y - a.y);
                    crossings.push(a.x + t * (b.x - a.x));
                }
            }
        }
        crossings.sort_by(|a, b| a.total_cmp(b));
        for pair in crossings.chunks_exact(2) {
            let x0 = (pair[0].floor() as isize).max(0) as usize;
            let x1 = (pair[1].ceil() as isize).min(pw as isize) as usize;
            for x in x0..x1 {
                let idx = (y * pw + x) * 4;
                pixels[idx] = color.r();
                pixels[idx + 1] = color.g();
                pixels[idx + 2] = color.b();
                pixels[idx + 3] = color.a();
            }
        }
    }

    let img = ColorImage::from_rgba_unmultiplied([pw, ph], &pixels);
    Some(ctx.load_texture(format!("svg:{cache_key}"), img, TextureOptions::LINEAR))
}

fn parse_svg_path_into_polygons(d: &str, out: &mut Vec<Vec<Pos2>>) {
    let tokens = tokenize_svg_path(d);
    let mut i = 0usize;
    let mut cmd = ' ';
    let mut cur = Pos2::ZERO;
    let mut start = Pos2::ZERO;
    let mut poly: Vec<Pos2> = Vec::new();
    let mut last_cubic_ctrl: Option<Pos2> = None;

    while i < tokens.len() {
        match &tokens[i] {
            SvgTok::Cmd(c) => {
                cmd = *c;
                i += 1;
                if cmd == 'Z' || cmd == 'z' {
                    if poly.len() >= 3 {
                        out.push(std::mem::take(&mut poly));
                    } else {
                        poly.clear();
                    }
                    cur = start;
                    last_cubic_ctrl = None;
                }
            }
            SvgTok::Num(_) => match cmd {
                'M' | 'm' => {
                    let Some(nx) = take_num(&tokens, &mut i) else { break };
                    let Some(ny) = take_num(&tokens, &mut i) else { break };
                    if poly.len() >= 3 {
                        out.push(std::mem::take(&mut poly));
                    } else {
                        poly.clear();
                    }
                    cur = if cmd == 'm' {
                        Pos2::new(cur.x + nx, cur.y + ny)
                    } else {
                        Pos2::new(nx, ny)
                    };
                    start = cur;
                    poly.push(cur);
                    // Implicit subsequent coordinates in SVG `M` act as `L`
                    cmd = if cmd == 'm' { 'l' } else { 'L' };
                    last_cubic_ctrl = None;
                }
                'L' | 'l' => {
                    let Some(nx) = take_num(&tokens, &mut i) else { break };
                    let Some(ny) = take_num(&tokens, &mut i) else { break };
                    cur = if cmd == 'l' {
                        Pos2::new(cur.x + nx, cur.y + ny)
                    } else {
                        Pos2::new(nx, ny)
                    };
                    poly.push(cur);
                    last_cubic_ctrl = None;
                }
                'H' | 'h' => {
                    let Some(nx) = take_num(&tokens, &mut i) else { break };
                    cur.x = if cmd == 'h' { cur.x + nx } else { nx };
                    poly.push(cur);
                    last_cubic_ctrl = None;
                }
                'V' | 'v' => {
                    let Some(ny) = take_num(&tokens, &mut i) else { break };
                    cur.y = if cmd == 'v' { cur.y + ny } else { ny };
                    poly.push(cur);
                    last_cubic_ctrl = None;
                }
                'C' | 'c' => {
                    let Some(x1) = take_num(&tokens, &mut i) else { break };
                    let Some(y1) = take_num(&tokens, &mut i) else { break };
                    let Some(x2) = take_num(&tokens, &mut i) else { break };
                    let Some(y2) = take_num(&tokens, &mut i) else { break };
                    let Some(x) = take_num(&tokens, &mut i) else { break };
                    let Some(y) = take_num(&tokens, &mut i) else { break };
                    let rel = cmd == 'c';
                    let p1 = abs_pt(cur, x1, y1, rel);
                    let p2 = abs_pt(cur, x2, y2, rel);
                    let p3 = abs_pt(cur, x, y, rel);
                    flatten_cubic(cur, p1, p2, p3, &mut poly);
                    cur = p3;
                    last_cubic_ctrl = Some(p2);
                }
                'S' | 's' => {
                    let Some(x2) = take_num(&tokens, &mut i) else { break };
                    let Some(y2) = take_num(&tokens, &mut i) else { break };
                    let Some(x) = take_num(&tokens, &mut i) else { break };
                    let Some(y) = take_num(&tokens, &mut i) else { break };
                    let rel = cmd == 's';
                    let p1 = match last_cubic_ctrl {
                        Some(lc) => Pos2::new(2.0 * cur.x - lc.x, 2.0 * cur.y - lc.y),
                        None => cur,
                    };
                    let p2 = abs_pt(cur, x2, y2, rel);
                    let p3 = abs_pt(cur, x, y, rel);
                    flatten_cubic(cur, p1, p2, p3, &mut poly);
                    cur = p3;
                    last_cubic_ctrl = Some(p2);
                }
                'Q' | 'q' => {
                    let Some(x1) = take_num(&tokens, &mut i) else { break };
                    let Some(y1) = take_num(&tokens, &mut i) else { break };
                    let Some(x) = take_num(&tokens, &mut i) else { break };
                    let Some(y) = take_num(&tokens, &mut i) else { break };
                    let rel = cmd == 'q';
                    let p1 = abs_pt(cur, x1, y1, rel);
                    let p2 = abs_pt(cur, x, y, rel);
                    for s in 1..=6 {
                        let t = s as f32 / 6.0;
                        let u = 1.0 - t;
                        poly.push(Pos2::new(
                            u * u * cur.x + 2.0 * u * t * p1.x + t * t * p2.x,
                            u * u * cur.y + 2.0 * u * t * p1.y + t * t * p2.y,
                        ));
                    }
                    cur = p2;
                    last_cubic_ctrl = None;
                }
                'A' | 'a' => {
                    // Advance past 7 arc params smoothly using endpoint line segment
                    let _ = take_num(&tokens, &mut i);
                    let _ = take_num(&tokens, &mut i);
                    let _ = take_num(&tokens, &mut i);
                    let _ = take_num(&tokens, &mut i);
                    let _ = take_num(&tokens, &mut i);
                    let Some(x) = take_num(&tokens, &mut i) else { break };
                    let Some(y) = take_num(&tokens, &mut i) else { break };
                    cur = abs_pt(cur, x, y, cmd == 'a');
                    poly.push(cur);
                    last_cubic_ctrl = None;
                }
                _ => {
                    i += 1;
                }
            },
        }
    }
    if poly.len() >= 3 {
        out.push(poly);
    }
}

fn abs_pt(cur: Pos2, x: f32, y: f32, rel: bool) -> Pos2 {
    if rel {
        Pos2::new(cur.x + x, cur.y + y)
    } else {
        Pos2::new(x, y)
    }
}

fn flatten_cubic(p0: Pos2, p1: Pos2, p2: Pos2, p3: Pos2, out: &mut Vec<Pos2>) {
    for step in 1..=8 {
        let t = step as f32 / 8.0;
        let u = 1.0 - t;
        let uu = u * u;
        let tt = t * t;
        out.push(Pos2::new(
            uu * u * p0.x + 3.0 * uu * t * p1.x + 3.0 * u * tt * p2.x + tt * t * p3.x,
            uu * u * p0.y + 3.0 * uu * t * p1.y + 3.0 * u * tt * p2.y + tt * t * p3.y,
        ));
    }
}

#[derive(Debug)]
enum SvgTok {
    Cmd(char),
    Num(f32),
}

fn take_num(toks: &[SvgTok], i: &mut usize) -> Option<f32> {
    if let Some(SvgTok::Num(n)) = toks.get(*i) {
        *i += 1;
        Some(*n)
    } else {
        None
    }
}

fn tokenize_svg_path(d: &str) -> Vec<SvgTok> {
    let mut out = Vec::new();
    let chars: Vec<char> = d.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() || ch == ',' {
            i += 1;
            continue;
        }
        if ch.is_ascii_alphabetic() && ch != 'e' && ch != 'E' {
            out.push(SvgTok::Cmd(ch));
            i += 1;
            continue;
        }
        let start = i;
        if ch == '-' || ch == '+' {
            i += 1;
        }
        let mut seen_dot = false;
        while i < chars.len() {
            let c = chars[i];
            if c.is_ascii_digit() {
                i += 1;
            } else if c == '.' && !seen_dot {
                seen_dot = true;
                i += 1;
            } else if (c == 'e' || c == 'E') && i + 1 < chars.len() {
                i += 1;
                if chars[i] == '-' || chars[i] == '+' {
                    i += 1;
                }
            } else {
                break;
            }
        }
        if let Ok(val) = chars[start..i].iter().collect::<String>().parse::<f32>() {
            out.push(SvgTok::Num(val));
        } else {
            i += 1;
        }
    }
    out
}
