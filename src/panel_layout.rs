//! Independent target-panel placement and gesture capture.
use std::sync::Mutex;
use mod_api::{ClientHost, ConfigPath, DrawContext, Flow, ItemKey, ItemStack,
    MouseButtonPreEvent, TouchInputEvent};

const PATH: &str = "hud/target_panel_layout.txt";
const MIN_SCALE: f32 = 0.65;
const MAX_SCALE: f32 = 2.5;
const MOUSE: u64 = u64::MAX;
const STALE_MS: u64 = 20_000;

#[derive(Clone, Copy)]
struct Finger { id: u64, at: [f32; 2] }
#[derive(Clone, Copy)]
struct Gesture {
    mid: [f32; 2],
    span: f32,
    origin: [f32; 2],
    scale: f32,
}
struct Layout {
    loaded: bool,
    anchor: Option<[f32; 2]>,
    scale: f32,
    gui: [f32; 2],
    body: [f32; 2],
    rect: [f32; 4],
    visible: bool,
    fingers: [Option<Finger>; 2],
    gesture: Option<Gesture>,
    last_input: u64,
    dirty: bool,
}
static STATE: Mutex<Layout> = Mutex::new(Layout {
    loaded: false, anchor: None, scale: 1.0, gui: [0.0; 2],
    body: [0.0; 2], rect: [0.0; 4], visible: false,
    fingers: [None; 2], gesture: None, last_input: 0, dirty: false,
});
fn lock() -> std::sync::MutexGuard<'static, Layout> {
    STATE.lock().unwrap_or_else(|p| p.into_inner())
}
fn distance(a: [f32; 2], b: [f32; 2]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    (dx*dx + dy*dy).sqrt()
}
impl Layout {
    fn fit_scale(&self, scale: f32) -> f32 {
        scale.clamp(MIN_SCALE, MAX_SCALE)
            .min(self.gui[0] / self.body[0].max(1.0))
            .min(self.gui[1] / self.body[1].max(1.0))
            .max(0.01)
    }
    fn clamp_pos(&self, at: [f32; 2], scale: f32) -> [f32; 2] {
        [at[0].clamp(0.0, (self.gui[0] - self.body[0] * scale).max(0.0)),
         at[1].clamp(0.0, (self.gui[1] - self.body[1] * scale).max(0.0))]
    }
    fn points(&self) -> Option<([f32; 2], f32)> {
        let a = self.fingers[0]?.at;
        Some(match self.fingers[1] {
            Some(b) => ([(a[0]+b.at[0])*0.5, (a[1]+b.at[1])*0.5], distance(a,b.at).max(4.0)),
            None => (a, 0.0),
        })
    }
    fn rebase(&mut self) {
        self.gesture = self.points().map(|(mid, span)| Gesture {
            mid, span, origin: [self.rect[0], self.rect[1]],
            scale: self.fit_scale(self.scale),
        });
    }
    fn hit(&self, p: [f32; 2], pad: f32) -> bool {
        let [x,y,w,h] = self.rect;
        self.visible && p[0] >= x-pad && p[0] <= x+w+pad &&
            p[1] >= y-pad && p[1] <= y+h+pad
    }
    fn begin(&mut self, id: u64, at: [f32; 2], now: u64) -> bool {
        if self.fingers.iter().flatten().any(|f| f.id == id) { return true; }
        if self.fingers[0].is_none() && self.hit(at, 4.0) {
            self.fingers[0] = Some(Finger { id, at });
        } else if self.fingers[1].is_none()
            && id != MOUSE && self.fingers[0].is_some_and(|f| f.id != MOUSE)
            && self.hit(at, 24.0) {
            self.fingers[1] = Some(Finger { id, at });
        } else { return false; }
        self.last_input = now;
        self.rebase();
        true
    }
    fn update(&mut self, id: u64, at: [f32; 2], now: u64) -> bool {
        let Some(f) = self.fingers.iter_mut().flatten().find(|f| f.id == id) else { return false; };
        if !at.iter().all(|v| v.is_finite()) { return true; }
        f.at = at;
        self.last_input = now;
        let (Some(g), Some((mid, span))) = (self.gesture, self.points()) else { return true; };
        if self.gui[0] <= 0.0 || self.gui[1] <= 0.0 { return true; }
        let scale = if g.span > 0.0 { self.fit_scale(g.scale * span / g.span) } else { g.scale };
        let ratio = scale / g.scale;
        // Keep the same content point beneath the midpoint while pinching.
        let pos = self.clamp_pos([mid[0] - (g.mid[0]-g.origin[0])*ratio,
                                  mid[1] - (g.mid[1]-g.origin[1])*ratio], scale);
        if distance(pos, [self.rect[0], self.rect[1]]) > 0.01 || (scale-self.fit_scale(self.scale)).abs() > 0.001 {
            self.anchor = Some([pos[0]/self.gui[0], pos[1]/self.gui[1]]);
            self.scale = scale;
            self.rect = [pos[0], pos[1], self.body[0]*scale, self.body[1]*scale];
            self.dirty = true;
        }
        true
    }
    fn end(&mut self, id: u64) -> bool {
        if self.fingers[0].is_some_and(|f| f.id == id) {
            self.fingers[0] = self.fingers[1].take();
        } else if self.fingers[1].is_some_and(|f| f.id == id) {
            self.fingers[1] = None;
        } else { return false; }
        self.rebase(); // Remaining finger continues without a jump.
        true
    }
    fn persist(&mut self, host: &dyn ClientHost) {
        if !self.dirty { return; }
        if let (Some(p), Ok(path)) = (self.anchor, ConfigPath::new(PATH)) {
            let text = format!("x={}\ny={}\nscale={}\n", p[0], p[1], self.scale);
            if host.config_files().write(&path, text.as_bytes()).is_ok() { self.dirty = false; }
        }
    }
}
pub fn hide() { lock().visible = false; }

pub fn tick(host: &dyn ClientHost) {
    let mut s = lock();
    if !s.loaded && host.playing() {
        s.loaded = true;
        if let Ok(path) = ConfigPath::new(PATH) {
            if let Ok(bytes) = host.config_files().read(&path) {
                if let Ok(text) = String::from_utf8(bytes) {
                    let read = |key: &str| text.lines().find_map(|l| l.strip_prefix(key))
                        .and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite());
                    if let (Some(x),Some(y)) = (read("x="),read("y=")) {
                        s.anchor = Some([x.clamp(0.0,1.0),y.clamp(0.0,1.0)]);
                        s.scale = read("scale=").unwrap_or(1.0).clamp(MIN_SCALE, MAX_SCALE);
                    }
                }
            }
        }
    }
    if !host.playing() || host.observed_screen_id().is_some() ||
        host.millis().saturating_sub(s.last_input) > STALE_MS {
        s.fingers = [None; 2];
        s.gesture = None;
        s.persist(host);
        if !host.playing() || host.observed_screen_id().is_some() { s.visible = false; }
        return;
    }
    if s.fingers[0].is_some_and(|f| f.id == MOUSE) {
        s.update(MOUSE, host.cursor(), host.millis());
    }
}
pub fn touch(host: &dyn ClientHost, event: &TouchInputEvent) -> Flow {
    let mut s = lock();
    let at = [event.point[0]*s.gui[0],event.point[1]*s.gui[1]];
    let handled = match event.phase {
        0 if host.playing() && host.observed_screen_id().is_none() =>
            s.begin(event.id, at, host.millis()),
        1 => s.update(event.id, at, host.millis()),
        2 | 3 => {
            if event.phase == 2 { s.update(event.id, at, host.millis()); }
            let done = s.end(event.id);
            if done && s.fingers[0].is_none() { s.persist(host); }
            done
        }
        _ => false,
    };
    if handled { Flow::Cancel } else { Flow::Continue }
}
pub fn mouse(host: &dyn ClientHost, event: &MouseButtonPreEvent) -> Flow {
    if event.button != 0 { return Flow::Continue; }
    let mut s = lock();
    let at = host.cursor();
    let handled = if event.pressed {
        host.playing() && host.observed_screen_id().is_none() && s.begin(MOUSE, at, host.millis())
    } else {
        s.update(MOUSE, at, host.millis());
        let done = s.end(MOUSE);
        if done { s.persist(host); }
        done
    };
    if handled { Flow::Cancel } else { Flow::Continue }
}

/// Map the original panel-local drawing coordinates to its current screen rect.
/// Only the drawing operations used by the target panel are forwarded.
pub struct PanelDraw<'a> {
    inner: &'a mut dyn DrawContext,
    at: [f32; 2],
    scale: f32,
}
pub fn begin_draw(inner: &mut dyn DrawContext, body: [f32; 2]) -> PanelDraw<'_> {
    let gui = inner.size();
    let mut s = lock();
    let changed = s.gui != gui || s.body != body;
    s.gui = gui;
    s.body = body;
    let scale = s.fit_scale(s.scale);
    let at = s.clamp_pos(s.anchor.map_or([(gui[0]-body[0]*scale)*0.5,6.0],
        |p| [p[0]*gui[0],p[1]*gui[1]]), scale);
    let at = [at[0].floor(),at[1].floor()];
    s.rect = [at[0],at[1],body[0]*scale,body[1]*scale];
    s.visible = gui[0] > 0.0 && gui[1] > 0.0;
    if changed && s.fingers[0].is_some() { s.rebase(); }
    PanelDraw { inner, at, scale }
}
impl PanelDraw<'_> {
    fn point(&self, p: [f32; 2]) -> [f32; 2] {
        [self.at[0]+p[0]*self.scale,self.at[1]+p[1]*self.scale]
    }
    fn rect(&self, r: [f32; 4]) -> [f32; 4] {
        let p = self.point([r[0],r[1]]);
        [p[0],p[1],r[2]*self.scale,r[3]*self.scale]
    }
}
impl DrawContext for PanelDraw<'_> {
    fn text_width(&self, text: &str) -> f32 { self.inner.text_width(text) }
    fn text(&mut self,text: &str,at: [f32;2],argb: u32,shadow: bool) {
        let at = self.point(at);
        if self.scale == 1.0 { self.inner.text(text,at,argb,shadow); }
        else { self.inner.text_scaled(text,at,argb,shadow,self.scale); }
    }
    fn item(&mut self,item: ItemKey,at: [f32;2],size: f32) -> bool {
        let at = self.point(at);
        self.inner.item(item,at,size*self.scale)
    }
    fn item_stack(&mut self,stack: &ItemStack,at: [f32;2],size: f32) -> bool {
        let at = self.point(at);
        self.inner.item_stack(stack,at,size*self.scale)
    }
    fn gui_nine_slice(&mut self,sprite: &str,rect: [f32;4],color: u32) {
        let rect = self.rect(rect);
        self.inner.gui_nine_slice(sprite,rect,color)
    }
    fn fill(&mut self,rect: [f32;4],argb: u32) {
        let rect = self.rect(rect);
        self.inner.fill(rect,argb)
    }
    fn sprite(&mut self,name: &str,src: [f32;4],dst: [f32;4],tint: Option<u32>) -> bool {
        let dst = self.rect(dst);
        self.inner.sprite(name,src,dst,tint)
    }
}
