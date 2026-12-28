//! The unread queue and the status are owned by Rust, separately from the floating
//! WebView. Coordinates sent to the panel are DIPs, monitor coordinates are physical.
use crate::{
    app::{App, dispatch},
    platform, ui,
};
use anyhow::{Result, ensure};
use search_agent::{
    engine::limit_articles,
    webview::{Role, View},
};
use serde_json::{Value, json};
use std::{borrow::Cow, collections::HashSet};
use windows::Win32::{
    Foundation::*,
    UI::{
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON},
        WindowsAndMessaging::*,
    },
};

const PER_SOURCE: usize = 60;
const STATUS: i32 = 46;
fn key(v: &Value) -> Cow<'_, str> {
    let field = |k: &str| v[k].as_str().unwrap_or_default();
    let raw = field("raw");
    if raw.is_empty() {
        Cow::Owned(format!("{}\0{}", field("title"), field("summary")))
    } else {
        Cow::Borrowed(raw)
    }
}

#[derive(Clone, Copy, Default)]
pub struct Geometry {
    pub bounds: RECT,
    pub ball: POINT,
    pub left: bool,
    pub dpi: f64,
    pub panel: Option<RECT>,
}

impl Geometry {
    fn hit(&self, pt: POINT) -> bool {
        let radius = (32. * self.dpi).round() as i64;
        let dx = i64::from(pt.x - self.ball.x) - radius;
        let dy = i64::from(pt.y - self.ball.y) - radius;
        dx * dx + dy * dy <= radius * radius
            || self.panel.is_some_and(|p| {
                pt.x >= p.left && pt.x < p.right && pt.y >= p.top && pt.y < p.bottom
            })
    }
}

#[derive(Clone, Copy)]
enum Motion {
    Move(POINT),
    Resize {
        point: POINT,
        size: (i32, i32),
        left: bool,
    },
}

pub struct Orb {
    pub view: Option<View>,
    pub visible: bool,
    loading: bool,
    pub expanded: bool,
    moving: Option<Motion>,
    pub geometry: Geometry,
    anchor: Option<POINT>,
    size: (i32, i32),
    font: i32,
    cards: Vec<Value>,
    sources: Value,
    status: Value,
    cards_dirty: bool,
    status_dirty: bool,
}
impl Orb {
    pub fn new(data: &Value) -> Self {
        Self {
            view: None,
            visible: false,
            loading: false,
            expanded: false,
            moving: None,
            geometry: Geometry::default(),
            anchor: None,
            size: (
                data["width"].as_i64().unwrap_or(300).clamp(220, 4000) as i32,
                data["height"].as_i64().unwrap_or(260).clamp(150, 4000) as i32,
            ),
            font: (data["fontScale"].as_f64().unwrap_or(1.) * 100.)
                .round()
                .clamp(85., 200.) as i32,
            cards: vec![],
            cards_dirty: false,
            status_dirty: false,
            sources: json!([]),
            status: json!({"collect":"还没开始采集","model":"模型没在跑","collectRunning":false,"modelRunning":false,"modelWarn":false}),
        }
    }
    pub fn running(&self) -> bool {
        self.status["collectRunning"] == true || self.status["modelRunning"] == true
    }
    pub fn preferences(&self) -> Value {
        json!({"width":self.size.0,"height":self.size.1,"fontScale":self.font as f64/100.})
    }
    fn send(&self, name: &str, payload: &Value) {
        if self.visible
            && let Some(view) = &self.view
        {
            ui::event(view, name, payload);
        }
    }
    fn send_cards(&self) {
        if self.visible
            && let Some(view) = &self.view
        {
            #[derive(serde::Serialize)]
            struct Cards<'a> {
                items: &'a [Value],
                sources: &'a Value,
            }
            ui::event(
                view,
                "orb:cards",
                &Cards {
                    items: &self.cards,
                    sources: &self.sources,
                },
            );
        }
    }
    pub fn flush(&mut self) {
        if std::mem::take(&mut self.status_dirty) {
            self.send("orb:status", &self.status);
        }
        if std::mem::take(&mut self.cards_dirty) {
            self.send_cards();
        }
    }
    fn send_font(&self) {
        self.send(
            "orb:font",
            &json!({"scale":self.font as f64/100.,"atMin":self.font<=85,"atMax":self.font>=200}),
        );
    }
    pub fn receive(&mut self, e: &Value) {
        match e["type"].as_str().unwrap_or("") {
            "articles" => {
                let Some(items) = e["fresh"].as_array() else {
                    return;
                };
                let mut known = self.cards.iter().map(key).collect::<HashSet<_>>();
                let added: Vec<_> = items
                    .iter()
                    .filter(|i| known.insert(key(i)))
                    .cloned()
                    .collect();
                if added.is_empty() {
                    return;
                }
                self.cards.extend(added);
                limit_articles(&mut self.cards, PER_SOURCE);
                self.cards_dirty = self.visible;
                return;
            }
            "sources" => {
                self.sources = e["sources"].clone();
                self.cards_dirty = self.visible;
                return;
            }
            "status" => {
                self.status["collect"] = e["message"].clone();
                self.status["collectRunning"] = e["running"].clone();
            }
            "agent-status" => {
                self.status["model"] = e["message"].clone();
                self.status["modelRunning"] = e["running"].clone();
                self.status["modelWarn"] = json!(e["tone"] == "warn");
            }
            "filtering" => {
                let pending = e["pending"].as_u64().unwrap_or(0);
                let retry = e["retry"].as_u64().unwrap_or(0);
                if e["passthrough"] == true {
                    self.status["model"] = json!("原文透传，未进行模型筛选");
                    self.status["modelRunning"] = json!(true);
                    self.status["modelWarn"] = json!(true);
                } else if e["active"] == true {
                    let mut label = if retry > 0 {
                        format!("正在重连（第 {retry} 次）")
                    } else {
                        let count = e["count"].as_u64().unwrap_or(0);
                        if pending == 0 {
                            format!("正在筛 {count} 条")
                        } else {
                            format!("正在筛 {count} 条，还排着 {pending} 条")
                        }
                    };
                    if let Some(model) = e["model"].as_str().filter(|s| !s.is_empty()) {
                        label.push_str(" · ");
                        label.push_str(model);
                    }
                    self.status["model"] = json!(label);
                    self.status["modelRunning"] = json!(true);
                    self.status["modelWarn"] = json!(retry > 0);
                } else if self.status["modelWarn"] != true {
                    self.status["model"] = json!(if pending > 0 {
                        format!("还排着 {pending} 条待筛")
                    } else {
                        format!(
                            "筛完了，等新内容（这轮已判 {} 条）",
                            e["judged"]
                                .as_u64()
                                .or_else(|| e["screened"].as_u64())
                                .unwrap_or(0)
                        )
                    });
                }
            }
            _ => return,
        }
        self.status_dirty = self.visible;
    }

    fn arrange(&self, area: RECT, dpi: f64) -> Geometry {
        let px = |n: i32| (f64::from(n) * dpi).round() as i32;
        let ball = px(64);
        let status = px(STATUS);
        let gap = px(10);
        let mut a = self.anchor.unwrap_or(POINT {
            x: area.right - ball - px(28),
            y: area.top + px(140),
        });
        a.x = a.x.clamp(area.left, (area.right - ball).max(area.left));
        a.y = a.y.clamp(
            area.top + status,
            (area.bottom - ball).max(area.top + status),
        );
        let left_room = a.x - area.left - gap;
        let right_room = area.right - a.x - ball - gap;
        let left = match self.moving {
            Some(Motion::Resize { left, .. }) => left,
            _ => right_room < px(self.size.0) && right_room < left_room,
        };
        let room = if left { left_room } else { right_room };
        let h = if self.expanded {
            px(self.size.1)
                .min(area.bottom - area.top - status)
                .max(ball)
        } else {
            ball
        };
        let w = if self.expanded {
            ball + gap + px(self.size.0).min(room).max(1)
        } else {
            px(232).min(room + ball + gap).max(ball)
        };
        let y = (a.y - (h - ball) / 2)
            .clamp(area.top + status, (area.bottom - h).max(area.top + status));
        let x = if left { a.x + ball - w } else { a.x };
        let bounds = RECT {
            left: x,
            top: y - status,
            right: x + w,
            bottom: y + h,
        };
        let panel = self.expanded.then_some(RECT {
            left: if left { x } else { a.x + ball + gap },
            top: y,
            right: if left { a.x - gap } else { x + w },
            bottom: y + h,
        });
        Geometry {
            bounds,
            ball: a,
            left,
            dpi,
            panel,
        }
    }
    fn advance(&mut self, point: POINT) {
        match self.moving {
            Some(Motion::Move(offset)) => {
                self.anchor = Some(POINT {
                    x: point.x - offset.x,
                    y: point.y - offset.y,
                });
            }
            Some(Motion::Resize {
                point: from,
                size,
                left,
            }) => {
                let d = self.geometry.dpi.max(1.);
                let dx = (f64::from(point.x - from.x) / d).round() as i32;
                let dy = (f64::from(point.y - from.y) / d).round() as i32;
                let next_width = (size.0 + if left { -dx } else { dx }).clamp(220, 4000);
                let next_height = (size.1 + 2 * dy).clamp(150, 4000);
                self.size = (next_width, next_height);
            }
            _ => {}
        }
    }
}

impl App {
    pub fn minimize(&mut self) -> Result<()> {
        if self.orb.visible || self.orb.loading {
            return Ok(());
        }
        if self.orb.view.is_some() {
            self.orb_ready(true);
            return Ok(());
        }
        self.orb.loading = true;
        let outcome = View::begin(&self.env, self.float.0, Role::Orb, move |view| {
            dispatch(move |app| {
                if !app.orb.loading || app.closing {
                    return;
                }
                match view.and_then(|v| {
                    ui::bind(&v)?;
                    Ok(v)
                }) {
                    Ok(v) => app.orb.view = Some(v),
                    Err(_) => app.orb_ready(false),
                }
            })
        });
        if outcome.is_err() {
            self.orb.loading = false;
        }
        outcome
    }
    pub fn orb_ready(&mut self, ok: bool) {
        self.orb.loading = false;
        if !ok || self.orb.view.is_none() {
            self.orb.view = None;
            self.restore();
            self.notice("error", "悬浮球加载失败，请重试。");
            return;
        }
        self.orb.visible = true;
        self.layout();
        self.position_orb();
        self.orb.send("orb:status", &self.orb.status);
        self.orb.send_cards();
        self.orb.send_font();
        self.orb_tick();
        self.timer(platform::ORB_TIMER, 32);
        if self.can_show_windows() {
            platform::visible(self.float.0, true, false);
            platform::visible(self.hwnd(), false, false);
        }
    }
    pub fn restore(&mut self) {
        self.cancel_timer(platform::ORB_TIMER);
        self.orb.visible = false;
        self.orb.moving = None;
        if self.orb.loading {
            self.orb.view = None;
            self.orb.loading = false;
        }
        if let Some(v) = &self.orb.view {
            let _ = v.present(false);
            // Allow outstanding replies to finish before releasing this renderer.
            self.timer(platform::ORB_TIMER, 600);
        }
        platform::visible(self.float.0, false, false);
        if self.can_show_windows() {
            platform::visible(self.hwnd(), true, !self.isolated);
        }
        self.layout();
    }
    pub fn position_orb(&mut self) {
        let (area, dpi) = platform::work_area(self.orb.anchor.unwrap_or_default());
        let g = self.orb.arrange(area, dpi);
        self.orb.anchor = Some(g.ball);
        self.orb.geometry = g;
        let r = g.bounds;
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        unsafe {
            let _ = SetWindowPos(
                self.float.0,
                Some(HWND_TOPMOST),
                r.left,
                r.top,
                w,
                h,
                SWP_NOACTIVATE,
            );
            if let Some(view) = &self.orb.view {
                let _ = view.bounds(
                    RECT {
                        right: w,
                        bottom: h,
                        ..Default::default()
                    },
                    true,
                );
                let _ = view.control.NotifyParentWindowPositionChanged();
            }
        }
        self.orb.send("orb:layout",&json!({"side":if g.left{"left"}else{"right"},"ballTop":f64::from(g.ball.y-r.top)/dpi,"statusHeight":STATUS}));
    }
    fn set_hit(&self, hit: bool) {
        unsafe {
            let hwnd = self.float.0;
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let bit = WS_EX_TRANSPARENT.0 as isize;
            let next = if hit { style & !bit } else { style | bit };
            if next != style {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
            }
        }
    }
    fn pointer(&self) -> POINT {
        #[cfg(feature = "desktop-qa")]
        if let Some(point) = self.qa.cursor {
            return point;
        }
        platform::cursor()
    }
    pub fn orb_tick(&mut self) {
        if !self.orb.visible {
            self.cancel_timer(platform::ORB_TIMER);
            if !self.orb.loading {
                self.orb.view = None;
                self.orb.expanded = false;
            }
            return;
        }
        let pt = self.pointer();
        if self.orb.moving.is_some() {
            self.orb.advance(pt);
            self.position_orb();
            if !self.isolated && unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } >= 0 {
                self.end_motion();
            }
        }
        let held = !self.isolated && unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0;
        if !held || self.orb.moving.is_some() {
            self.set_hit(self.orb.moving.is_some() || self.orb.geometry.hit(pt));
        }
    }
    fn end_motion(&mut self) {
        if self.orb.moving.take().is_some() {
            self.timer(platform::ORB_TIMER, 32);
            self.position_orb();
            self.changed(true);
        }
    }
    pub fn orb_request(&mut self, cmd: &str, args: &Value) -> Result<()> {
        ensure!(self.orb.visible, "悬浮球未打开");
        let pt = self.pointer();
        match cmd {
            "orb:restore" => self.restore(),
            "orb:mark-read" => {
                self.orb.cards.clear();
                self.orb.send_cards();
            }
            "orb:expanded" => {
                self.orb.expanded = args[0] == true;
                self.position_orb();
            }
            "orb:font-step" => {
                let step = args[0].as_i64().unwrap_or_default().signum() as i32;
                self.orb.font = (self.orb.font + 15 * step).clamp(85, 200);
                self.orb.send_font();
                self.changed(true);
            }
            "orb:interactive" => self.orb_tick(),
            "orb:drag-start" | "orb:resize-start" => {
                let g = self.orb.geometry;
                self.orb.moving = Some(if cmd == "orb:drag-start" {
                    Motion::Move(POINT {
                        x: pt.x - g.ball.x,
                        y: pt.y - g.ball.y,
                    })
                } else {
                    Motion::Resize {
                        point: pt,
                        size: self.orb.size,
                        left: g.left,
                    }
                });
                self.timer(platform::ORB_TIMER, 16);
                self.set_hit(true);
            }
            "orb:drag-end" | "orb:resize-end" => self.end_motion(),
            _ => anyhow::bail!("未知悬浮球操作"),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn geometry_accounts_for_dpi_negative_coordinates_and_hit_testing() {
        for d in [1., 1.25, 1.5, 2., 2.5] {
            let area = RECT {
                left: -1600,
                right: 0,
                top: -300,
                bottom: 700,
            };
            let mut o = Orb::new(&json!({"width":360,"height":310}));
            o.expanded = true;
            for x in [-1900, -1450, -900, -10, 100] {
                for y in [-310, 0, 550, 1100] {
                    o.anchor = Some(POINT { x, y });
                    let g = o.arrange(area, d);
                    let r = g.bounds;
                    assert!(
                        r.left >= area.left
                            && r.right <= area.right
                            && r.top >= area.top
                            && r.bottom <= area.bottom
                    );
                    assert!(!g.hit(POINT {
                        x: r.left + 10,
                        y: r.top + 4
                    }));
                    let rad = (32. * d) as i32;
                    assert!(g.hit(POINT {
                        x: g.ball.x + rad,
                        y: g.ball.y + rad
                    }));
                    let p = g.panel.unwrap();
                    assert!(g.hit(POINT {
                        x: p.left + 20,
                        y: p.top + 4
                    }));
                }
            }
        }
    }
    #[test]
    fn independent_unread_limits_and_retry_warning() {
        let mut o = Orb::new(&Value::Null);
        let all = (0..150)
            .map(|n| json!({"ts":n,"originId":(n%2).to_string(),"raw":n.to_string()}))
            .collect::<Vec<_>>();
        for _ in 0..2 {
            o.receive(&json!({"type":"articles","fresh":all}));
        }
        o.receive(&json!({"type":"articles","articles":[]}));
        assert_eq!(o.cards.len(), 120);
        assert_eq!(o.cards[0]["ts"], 149);
        assert_eq!(o.cards[119]["ts"], 30);
        o.receive(&json!({"type":"agent-status","running":true,"tone":"warn","message":"断开"}));
        o.receive(&json!({"type":"filtering","active":false}));
        assert_eq!(o.status["model"], "断开");
    }
}
