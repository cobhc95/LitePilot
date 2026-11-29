//! Owner-drawn bits of the popup: the Stop button's spinner, model logos, the stat line and the loading steps.
use super::*;
use crate::windows::util;

/// The Stop button while a reply loads: a faint ring with a comet whose tail fades, turning smoothly with the clock.
/// Drawn on a throwaway bitmap the size of the button (a few KB, freed at once) so it never flickers.
pub(super) unsafe fn draw_busy_button(d: &DRAWITEMSTRUCT) {
    let a = app();
    let r = d.rcItem;
    let (w_, h_) = (r.right - r.left, r.bottom - r.top);
    let mem = CreateCompatibleDC(d.hDC);
    let bmp = CreateCompatibleBitmap(d.hDC, w_, h_);
    let old = SelectObject(mem, bmp as _);
    let local = RECT { left: 0, top: 0, right: w_, bottom: h_ };
    FillRect(mem, &local, a.field_brush);
    let hot = a.hot == d.hwndItem;
    if hot || d.itemState & ODS_SELECTED != 0 {
        let c = if d.itemState & ODS_SELECTED != 0 { a.theme.bg } else { a.theme.bubble };
        if !images::smooth_round(mem, &RECT { left: 1, top: 1, right: w_ - 1, bottom: h_ - 1 }, Some((c, 255)), None, w_.max(h_)) {
            let (b, p) = (CreateSolidBrush(c), CreatePen(PS_SOLID, 1, c));
            let (ob, op) = (SelectObject(mem, b as _), SelectObject(mem, p as _));
            Ellipse(mem, 1, 1, w_ - 1, h_ - 1);
            SelectObject(mem, ob);
            SelectObject(mem, op);
            DeleteObject(b as _);
            DeleteObject(p as _);
        }
    }
    let t = a.t0.map_or(0.0, |t| t.elapsed().as_secs_f32());
    let radius = (w_.min(h_) / 2 - 3).max(6);
    let (cx, cy) = (w_ / 2, h_ / 2);
    // Smooth anti-aliased ring with a glow; the plain GDI ring below is only the fallback.
    let smooth = images::spinner(mem, cx as f32, cy as f32, radius as f32 - 2.0, (w_ as f32 / 16.0).max(1.8), t * 400.0, a.theme.bubble, a.theme.accent);
    let nb = GetStockObject(NULL_BRUSH);
    let ob = SelectObject(mem, nb);
    let track = CreatePen(PS_SOLID, 2, a.theme.bubble);
    let op = SelectObject(mem, track as _);
    if !smooth { Ellipse(mem, cx - radius, cy - radius, cx + radius, cy + radius); }
    // The comet: 12 short arcs from a faint tail up to the bright head, going around once every 0.9 s.
    let head = t * std::f32::consts::TAU / 0.9;
    let pt = |ang: f32| ((cx as f32 + radius as f32 * ang.cos()) as i32, (cy as f32 + radius as f32 * ang.sin()) as i32);
    const SEGS: i32 = 12;
    let step = 0.14f32;
    for i in 0..if smooth { 0 } else { SEGS } {
        let k = (i + 1) as f32 / SEGS as f32;
        let pen = CreatePen(PS_SOLID, 2, mix_colors(a.theme.bubble, a.theme.accent, k * k));
        SelectObject(mem, pen as _);
        let from = head - (SEGS - i) as f32 * step;
        let (p1, p2) = (pt(from + step), pt(from));
        Arc(mem, cx - radius, cy - radius, cx + radius, cy + radius, p1.0, p1.1, p2.0, p2.1);
        SelectObject(mem, track as _);
        DeleteObject(pen as _);
    }
    SelectObject(mem, op);
    SelectObject(mem, ob);
    DeleteObject(track as _);
    // The stop icon: a solid rounded square in the accent colour with a soft halo, matching the glowing ring.
    let core = (w_.min(h_) as f32 * 0.25).round() as i32;
    let sq = |grow: i32| RECT { left: cx - core / 2 - grow, top: cy - core / 2 - grow, right: cx - core / 2 + core + grow, bottom: cy - core / 2 + core + grow };
    let drawn = images::smooth_round(mem, &sq(core / 3 + 1), Some((a.theme.accent, 30)), None, core * 3 / 4 + 2 * (core / 3 + 1))
        && images::smooth_round(mem, &sq(core / 6 + 1), Some((a.theme.accent, 56)), None, core * 3 / 4 + 2 * (core / 6 + 1))
        && images::smooth_round(mem, &sq(0), Some((a.theme.accent, 255)), None, core * 3 / 4);
    if !drawn {
        let icons = SelectObject(mem, a.icon_font() as _);
        SetBkMode(mem, 1);
        SetTextColor(mem, a.theme.accent);
        let g = w("\u{E71A}");
        let mut gr = local;
        DrawTextW(mem, g.as_ptr(), 1, &mut gr, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        SelectObject(mem, icons);
    }
    BitBlt(d.hDC, r.left, r.top, w_, h_, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old);
    DeleteObject(bmp as _);
    DeleteDC(mem);
}

pub(super) fn mix_colors(x: u32, y: u32, t: f32) -> u32 {
    (0..3).fold(0u32, |acc, i| {
        let (p, q) = (((x >> (8 * i)) & 255) as f32, ((y >> (8 * i)) & 255) as f32);
        acc | (((p + (q - p) * t) as u32 & 255) << (8 * i))
    })
}

/// Draws the Claude spark, the ChatGPT knot, the Gemini sparkle, the Meta loop, or the DeepSeek whale, `size` px tall,
/// left edge at `x`, centered on `cy`. Anti-aliased; plain GDI lines if GDI+ is missing.
pub unsafe fn draw_logo(dc: HDC, kind: &str, x: i32, cy: i32, size: i32, color: u32) {
    let (cx, cyf, r) = (x as f32 + size as f32 / 2.0, cy as f32, size as f32 / 2.0);
    let p = |dx: f32, dy: f32| [cx + dx * r, cyf + dy * r];
    let tau = std::f32::consts::TAU;
    let mut strokes: Vec<Vec<[f32; 2]>> = vec![];
    let mut dots: Vec<(f32, f32, f32)> = vec![];
    if kind == "meta" {
        // The Meta AI loop: a lemniscate (infinity) curve, drawn as one closed line.
        strokes.push((0..=72).map(|i| {
            let t = i as f32 * tau / 72.0;
            let (s, c) = (t.sin(), t.cos());
            let d = 1.0 + s * s;
            p(c / d, s * c / d)
        }).collect());
    } else if kind == "claude" {
        for k in 0..4 {
            let t = k as f32 * std::f32::consts::FRAC_PI_4;
            strokes.push(vec![p(-t.cos(), -t.sin()), p(t.cos(), t.sin())]);
        }
    } else if kind == "gemini" {
        // A four-pointed sparkle.
        let q = 0.2;
        strokes.push([(0.0, -1.0), (q, -q), (1.0, 0.0), (q, q), (0.0, 1.0), (-q, q), (-1.0, 0.0), (-q, -q), (0.0, -1.0)].iter().map(|&(a, b)| p(a, b)).collect());
    } else if kind == "deepseek" {
        // DeepSeek's whale: a rounded body open at the back, a raised tail fluke, and an eye.
        let (bx, by, rx, ry) = (-0.15f32, 0.12f32, 0.8f32, 0.5f32);
        let mut body: Vec<[f32; 2]> = (0..=48).map(|i| {
            let t = (20.0 + 320.0 * i as f32 / 48.0).to_radians();
            p(bx + rx * t.cos(), by + ry * t.sin())
        }).collect();
        // From the top of the open back, out to the fluke and back down to the bottom.
        let (ec, es) = (20f32.to_radians().cos(), 20f32.to_radians().sin());
        body.extend([p(0.74, -0.32), p(1.0, -0.55), p(0.92, -0.05), p(bx + rx * ec, by + ry * es)]);
        strokes.push(body);
        let e = p(-0.58, -0.02);
        dots.push((e[0], e[1], (size as f32 / 14.0).max(0.9)));
    } else {
        // The ChatGPT knot: three ellipses turned 60 degrees apart.
        for k in 0..3 {
            let rot = k as f32 * std::f32::consts::FRAC_PI_3;
            strokes.push((0..=36).map(|i| {
                let a = i as f32 * tau / 36.0;
                let (ex, ey) = (0.42 * a.cos(), a.sin());
                p(ex * rot.cos() - ey * rot.sin(), ex * rot.sin() + ey * rot.cos())
            }).collect());
        }
    }
    let width = (size as f32 / 9.0).max(1.1);
    if crate::windows::images::smooth_lines(dc, &strokes, &dots, width, color) { return; }
    let pen = CreatePen(PS_SOLID, 1.max(size / 9), color);
    let old = SelectObject(dc, pen as _);
    for s in &strokes {
        let pts: Vec<POINT> = s.iter().map(|q| POINT { x: q[0].round() as i32, y: q[1].round() as i32 }).collect();
        Polyline(dc, pts.as_ptr(), pts.len() as i32);
    }
    let brush = CreateSolidBrush(color);
    let ob = SelectObject(dc, brush as _);
    for &(dx, dy, dr) in &dots {
        let d = dr.ceil() as i32;
        Ellipse(dc, dx as i32 - d, dy as i32 - d, dx as i32 + d + 1, dy as i32 + d + 1);
    }
    SelectObject(dc, ob);
    DeleteObject(brush as _);
    SelectObject(dc, old);
    DeleteObject(pen as _);
}

/// A copy button: two stroked rounded sheets (a tick when `done`), with a soft rounded wash behind it while the pointer is on it.
unsafe fn copy_button(dc: HDC, r: &RECT, cur: POINT, bg: u32, text: u32, muted: u32, dpi: i32, done: bool) {
    let over = cur.x >= r.left && cur.x < r.right && cur.y >= r.top && cur.y < r.bottom;
    let ink = if over || done { text } else { muted };
    let sw = (1.6 * dpi as f32 / 96.0).max(1.4);
    if over { images::smooth_round(dc, r, Some((mix_colors(bg, text, 0.14), 255)), None, 8 * dpi / 96); }
    let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    let u = ((r.right - r.left) / 5).max(3);
    if done {
        let pen = CreatePen(PS_SOLID, sw.round() as i32, ink);
        let old = SelectObject(dc, pen as _);
        let pts = [POINT { x: cx - u, y: cy }, POINT { x: cx - u / 3, y: cy + u * 2 / 3 }, POINT { x: cx + u, y: cy - u * 2 / 3 }];
        Polyline(dc, pts.as_ptr(), 3);
        SelectObject(dc, old);
        DeleteObject(pen as _);
        return;
    }
    let rad = 4 * dpi / 96 + 2;
    let wash = if over { mix_colors(bg, text, 0.14) } else { bg };
    let s = r.right - r.left;
    let (bw, o) = (s * 10 / 21, (s / 8).max(2));
    let back = RECT { left: cx - bw / 2 + o, top: cy - bw / 2 - o, right: cx - bw / 2 + o + bw, bottom: cy - bw / 2 - o + bw };
    let front = RECT { left: cx - bw / 2 - o, top: cy - bw / 2 + o, right: cx - bw / 2 - o + bw, bottom: cy - bw / 2 + o + bw };
    images::smooth_round(dc, &back, None, Some((ink, 255, sw)), rad);
    images::smooth_round(dc, &front, Some((wash, 255)), Some((ink, 255, sw)), rad);
}

/// Draws, in the small line reserved after each reply, a "Copy" link; under the newest reply it follows the speed
/// (and the tip, if any, with its x). Drawn, never inserted, so none of it can be selected or copied with the chat.
pub(super) unsafe fn stat_paint(view: HWND) {
    let a = app();
    TIP_CLOSE.set(RECT { left: 0, top: 0, right: 0, bottom: 0 });
    COPY_LINKS.with_borrow_mut(|l| l.clear());
    REPLY_ZONES.with_borrow_mut(|z| z.clear());
    if a.streaming { return; }
    let stat = LAST_STAT.with_borrow(|s| s.clone());
    let tip = TIP.with_borrow(|t| t.clone());
    let mut rc: RECT = std::mem::zeroed();
    GetClientRect(view, &mut rc);
    let (opens, ends) = bubbles::marks(view);
    let mut cur: POINT = std::mem::zeroed();
    GetCursorPos(&mut cur);
    ScreenToClient(view, &mut cur);
    let (first, last) = bubbles::visible_range(view, &rc);
    let dc = bubbles::dc_of(view);
    let dpi = GetDpiForWindow(view).max(96) as i32;
    let font = CreateFontW(-(11 * dpi / 96), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w(&a.theme.font).as_ptr());
    let uf = CreateFontW(-(11 * dpi / 96), 0, 0, 0, 400, 0, 1, 0, 1, 0, 0, 5, 0, w(&a.theme.font).as_ptr());
    let old = SelectObject(dc, font as _);
    SetBkMode(dc, 1);
    SetTextColor(dc, a.theme.muted);
    let ext = |s: &str| {
        let t = w(s);
        let mut sz: SIZE = std::mem::zeroed();
        GetTextExtentPoint32W(dc, t.as_ptr(), t.len() as i32 - 1, &mut sz);
        sz
    };
    let sep = "   \u{00B7}   ";
    let gap = 10 * dpi / 96;
    // Newest first; `this` counts from the newest reply. Only marks in the visible text are asked where they are.
    for (this, &cp) in ends.iter().rev().enumerate() {
        if cp > last + 1 { continue; }
        if cp < first.saturating_sub(1) { break; } // this one and every earlier one are above the visible part
        let p = bubbles::char_pos(view, cp);
        if p.y < 0 { break; }
        if p.y > rc.bottom { continue; }
        let has_text = a.msgs.iter().rev().filter(|m| m.role == "assistant").nth(this).is_some_and(|m| !m.text.trim().is_empty());
        // Only the newest reply carries the speed and the tip.
        let (stat, tip) = if this == 0 { (stat.as_str(), tip.clone()) } else { ("", None) };
        // The tip follows the speed when both fit on the line; otherwise the tip goes alone.
        let line = match &tip {
            Some(tp) if !stat.is_empty() && p.x + ext(&format!("{stat}{sep}{tp}")).cx + gap + ext("\u{00D7}").cx < rc.right => format!("{stat}{sep}{tp}"),
            Some(tp) => tp.clone(),
            None => stat.to_string(),
        };
        let mut x = p.x;
        if !line.is_empty() {
            let t = w(&line);
            TextOutW(dc, x, p.y + 1, t.as_ptr(), t.len() as i32 - 1);
            x += ext(&line).cx;
        }
        if tip.is_none() && has_text {
            // The reply's zone: from just under the bubble before it to this line, so hovering anywhere on it shows the buttons.
            let ch = ext("Copy").cy;
            let top = opens.iter().rev().find(|&&c| c < cp).map_or(i32::MIN / 2, |&c| if c < first.saturating_sub(1) { i32::MIN / 2 } else { bubbles::char_pos(view, c).y + 3 * ch });
            REPLY_ZONES.with_borrow_mut(|z| z.push((top, p.y + ch + 6 * dpi / 96, this)));
            // A small copy button, drawn only while the pointer is over this reply (or for a moment after copying).
            let done = COPY_DONE.get() && this == 0;
            if HOVER_K.get() == Some(this) || done {
                if !line.is_empty() { x += gap; }
                let s = ch + 6 * dpi / 96;
                let r = RECT { left: x, top: p.y - 3 * dpi / 96, right: x + s, bottom: p.y - 3 * dpi / 96 + s };
                copy_button(dc, &r, cur, a.theme.bg, a.theme.text, a.theme.muted, dpi, done);
                COPY_LINKS.with_borrow_mut(|l| l.push((r, this)));
            }
        }
        if tip.is_some() {
            let xx = x + gap;
            let c = w("\u{00D7}");
            TextOutW(dc, xx, p.y + 1, c.as_ptr(), c.len() as i32 - 1);
            let cs = ext("\u{00D7}");
            TIP_CLOSE.set(RECT { left: xx - 4 * dpi / 96, top: p.y, right: xx + cs.cx + 4 * dpi / 96, bottom: p.y + cs.cy + 2 });
        }
    }
    // Your own messages: a copy button right-aligned under the bubble, shown while the pointer is over it.
    let pairs = opens.len() / 2;
    let ch = 11 * dpi / 96 + 4;
    let s = ext("Copy").cy + 6 * dpi / 96; // same size as the reply's copy button
    let from = opens.partition_point(|&c| c < first);
    for idx in (from - from % 2) / 2..pairs {
        let (st, en) = (opens[idx * 2], opens[idx * 2 + 1]);
        if en + 1 < first { continue; }
        if st > last + 1 { break; }
        let (tp, q) = (bubbles::char_pos(view, st), bubbles::char_pos(view, en + 1));
        if q.y < 0 { continue; }
        if tp.y > rc.bottom { break; }
        let key = USER_KEY + (pairs - 1 - idx);
        let (zt, mut zb) = (tp.y - 6 * dpi / 96, q.y + 2 * ch + s + 6 * dpi / 96);
        if HOVER_K.get() == Some(key) {
            // The bubble's right edge and bottom, found by walking its pixels; the button sits just under its corner.
            let page = a.theme.bg;
            let y = tp.y.max(0) + ch;
            let mut x = rc.right - 1;
            while x > 0 && GetPixel(dc, x, y) == page { x -= 1; }
            let right = x + 1;
            let mut by = y;
            while by < rc.bottom - 1 && GetPixel(dc, (right - 8 * dpi / 96).max(0), by) != page { by += 1; }
            let r = RECT { left: right - s, top: by + 3 * dpi / 96, right, bottom: by + 3 * dpi / 96 + s };
            zb = zb.max(r.bottom + 4 * dpi / 96);
            copy_button(dc, &r, cur, a.theme.bg, a.theme.text, a.theme.muted, dpi, false);
            COPY_LINKS.with_borrow_mut(|l| l.push((r, key)));
        }
        // Your zones go first, so the reply below never takes the pointer from your button.
        REPLY_ZONES.with_borrow_mut(|z| z.insert(0, (zt, zb, key)));
    }
    SelectObject(dc, old);
    DeleteObject(font as _);
    DeleteObject(uf as _);
    bubbles::release(view, dc);
}

/// The steps under a reply that's loading: done ones with a tick, the current one with a turning ring and
/// a light sweeping across its words. Drawn off-screen and copied in one go, so it never flickers.
pub(super) unsafe fn status_paint(view: HWND) {
    let a = app();
    if !status_showing(a) { return; }
    let mut rc: RECT = std::mem::zeroed();
    GetClientRect(view, &mut rc);
    let top = bubbles::char_pos(view, a.stream_start);
    let n = a.steps.len() as i32;
    let dc = bubbles::dc_of(view);
    let old_f = SelectObject(dc, a.font as _);
    let mut tm: TEXTMETRICW = std::mem::zeroed();
    GetTextMetricsW(dc, &mut tm);
    SelectObject(dc, old_f);
    let lh = if n > 1 { (bubbles::char_pos(view, a.stream_start + 1).y - top.y).max(tm.tmHeight) } else { tm.tmHeight + tm.tmHeight / 2 };
    let (w, h) = (rc.right, lh * n);
    if top.y + h < 0 || top.y > rc.bottom || w <= 0 { bubbles::release(view, dc); return; }
    let mem = CreateCompatibleDC(dc);
    let bmp = CreateCompatibleBitmap(dc, w, h);
    let old_b = SelectObject(mem, bmp as _);
    let bg = CreateSolidBrush(a.theme.bg);
    let all = RECT { left: 0, top: 0, right: w, bottom: h };
    FillRect(mem, &all, bg);
    DeleteObject(bg as _);
    let old_m = SelectObject(mem, a.font as _);
    SetBkMode(mem, 1);
    let icon = tm.tmHeight * 3 / 4;
    let tx = top.x + icon + tm.tmAveCharWidth;
    for (i, (label, t)) in a.steps.iter().enumerate() {
        let y = i as i32 * lh + (lh - tm.tmHeight) / 2;
        let (ix, iy) = (top.x, y + (tm.tmHeight - icon) / 2);
        if i + 1 < a.steps.len() {
            let secs = a.steps[i + 1].1.duration_since(*t).as_secs();
            SetTextColor(mem, a.theme.muted);
            let tick = util::w("\u{2713}");
            TextOutW(mem, ix, y, tick.as_ptr(), 1);
            let l = util::w(&status_done(label, secs));
            TextOutW(mem, tx, y, l.as_ptr(), l.len() as i32 - 1);
            continue;
        }
        // The ring: a smooth glowing comet going round (plain GDI arc only if GDI+ is missing).
        let (cx, cy) = (ix + icon / 2, iy + icon / 2);
        let width = (icon as f32 / 8.0).max(1.8);
        let deg = (a.spin % 30) as f32 / 30.0 * 360.0;
        if !images::spinner(mem, cx as f32, cy as f32, icon as f32 / 2.0 - width, width, deg, a.theme.bg, a.theme.accent) {
            let pen = CreatePen(0, (icon / 7).max(2), a.theme.muted);
            let old_p = SelectObject(mem, pen as _);
            let ang = deg.to_radians();
            let r = icon as f32 / 2.0;
            let (sx, sy) = (cx + (r * ang.cos()) as i32, cy - (r * ang.sin()) as i32);
            let (ex, ey) = (cx + (r * (ang + 1.9).cos()) as i32, cy - (r * (ang + 1.9).sin()) as i32);
            Arc(mem, ix, iy, ix + icon, iy + icon, sx, sy, ex, ey);
            SelectObject(mem, old_p);
            DeleteObject(pen as _);
        }
        // The shimmer: each letter lit by how close it is to a band moving left to right.
        let text: Vec<u16> = format!("{label}\u{2026}").encode_utf16().collect();
        let mut sz: SIZE = std::mem::zeroed();
        GetTextExtentPoint32W(mem, text.as_ptr(), text.len() as i32, &mut sz);
        let band = (tm.tmAveCharWidth * 6) as f32;
        let span = sz.cx as f32 + band * 2.0;
        let hx = (a.spin % 48) as f32 / 48.0 * span - band;
        let mut x = tx;
        for c in &text {
            let mut cs: SIZE = std::mem::zeroed();
            GetTextExtentPoint32W(mem, c, 1, &mut cs);
            let d = ((x - tx) as f32 + cs.cx as f32 / 2.0 - hx).abs();
            SetTextColor(mem, mix_colors(a.theme.muted, a.theme.text, (1.0 - d / band).max(0.0)));
            TextOutW(mem, x, y, c, 1);
            x += cs.cx;
        }
    }
    BitBlt(dc, 0, top.y, w, h, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old_m);
    SelectObject(mem, old_b);
    DeleteObject(bmp as _);
    DeleteDC(mem);
    bubbles::release(view, dc);
}
