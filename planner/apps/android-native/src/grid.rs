use super::{screens, time, Result};
use crate::timeline;
use jni::{
    objects::{GlobalRef, JObject, JValue},
    JNIEnv,
};
use planner_domain::TimeSpan;

pub struct Block {
    pub id: String,
    pub label: String,
    pub title: String,
    pub span: TimeSpan,
}

pub struct Grid {
    frame: GlobalRef,
    scroll: GlobalRef,
    day: TimeSpan,
    blocks: Vec<Block>,
    density: f32,
    drawn_width: i32,
}

impl Grid {
    pub fn new(
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        root: &JObject<'_>,
        day: TimeSpan,
        blocks: Vec<Block>,
    ) -> Result<Self> {
        let frame = screens::named_ref(env, a, root, "today_timeline")?;
        let scroll = screens::named_ref(env, a, root, "today_scroll")?;
        let resources = env
            .call_method(a, "getResources", "()Landroid/content/res/Resources;", &[])?
            .l()?;
        let metrics = env
            .call_method(
                resources,
                "getDisplayMetrics",
                "()Landroid/util/DisplayMetrics;",
                &[],
            )?
            .l()?;
        let density = env.get_field(metrics, "density", "F")?.f()?;
        let grid = Self {
            frame,
            scroll,
            day,
            blocks,
            density,
            drawn_width: 0,
        };
        screens::int(
            env,
            grid.frame.as_obj(),
            "setMinimumHeight",
            grid.px(timeline::scale(day.end_utc() - day.start_utc()) + 12),
        )?;
        Ok(grid)
    }

    fn px(&self, dp: i32) -> i32 {
        (dp as f32 * self.density).round() as i32
    }

    pub fn at_top(&self, env: &mut JNIEnv<'_>) -> Result<bool> {
        Ok(env.call_method(self.scroll.as_obj(), "getScrollY", "()I", &[])?.i()? == 0)
    }

    pub fn showing(&self, env:&mut JNIEnv<'_>)->Result<bool>{
        Ok(env.call_method(self.frame.as_obj(),"getVisibility","()I",&[])?.i()?==0)
    }

    pub fn toggle(&mut self, env: &mut JNIEnv<'_>) -> Result<bool> {
        let show = env.call_method(self.frame.as_obj(), "getVisibility", "()I", &[])?.i()? != 0;
        screens::int(env, self.frame.as_obj(), "setVisibility", if show { 0 } else { 8 })?;
        if show {
            self.drawn_width = 0; // restore the anchor at the first planned block
        } else {
            env.call_method(self.scroll.as_obj(), "scrollTo", "(II)V", &[JValue::Int(0), JValue::Int(0)])?;
        }
        Ok(show)
    }

    pub fn rows(
        &mut self,
        env: &mut JNIEnv<'_>,
        activity: &JObject<'_>,
    ) -> Result<Option<Vec<(GlobalRef, String)>>> {
        let frame = self.frame.as_obj();
        let width = env.call_method(frame, "getWidth", "()I", &[])?.i()?;
        if width <= self.px(56) || self.drawn_width == width {
            return Ok(None);
        }
        let first = self.drawn_width == 0;
        self.drawn_width = width;
        env.call_method(frame, "removeAllViews", "()V", &[])?;
        let gutter = self.px(53);
        let pad = self.px(3);
        let start = self.day.start_utc();
        let end = self.day.end_utc();
        for t in (start..end).step_by(3600) {
            env.with_local_frame(16, |env| -> Result<()> {
                let top = self.px(timeline::scale(t - start) + 6);
                let label = screens::new_view(env, activity, "android/widget/TextView")?;
                screens::set_text(env, &label, &time::clock(t)?)?;
                screens::int(env, &label, "setTextColor", 0xff475569_u32 as i32)?;
                env.call_method(&label, "setTextSize", "(F)V", &[JValue::Float(12.0)])?;
                screens::int(env, &label, "setImportantForAccessibility", 2)?;
                attach(env, frame, &label, (0, top, gutter - pad, self.px(23)))?;
                let line = screens::new_view(env, activity, "android/view/View")?;
                screens::int(env, &line, "setBackgroundColor", 0xffdbe5f1_u32 as i32)?;
                attach(
                    env,
                    frame,
                    &line,
                    (gutter, top + self.px(7), (width - gutter).max(1), 1),
                )
            })?;
        }
        let ranges: Vec<_> = self
            .blocks
            .iter()
            .map(|b| (b.span.start_utc(), b.span.end_utc()))
            .collect();
        let slots = timeline::blocks(start, end, &ranges);
        let mut controls = Vec::new();
        for slot in slots
            .into_iter()
            .filter(|slot| slot.lane < timeline::MAX_LANES)
        {
            let b = &self.blocks[slot.idx];
            let (button, id) = env.with_local_frame(24, |env| -> Result<_> {
                let button = screens::inflate(env, activity, "timeline_block")?;
                let compact = slot.lanes > 1 || slot.height_dp < 32;
                screens::button_text(env, &button, if compact { &b.title } else { &b.label })?;
                let description = env.new_string(&b.label)?;
                env.call_method(
                    &button,
                    "setContentDescription",
                    "(Ljava/lang/CharSequence;)V",
                    &[JValue::Object(description.as_ref())],
                )?;
                let col = (width - gutter) / (slot.lanes as i32);
                attach(
                    env,
                    frame,
                    &button,
                    (
                        gutter + pad + slot.lane as i32 * col,
                        self.px(slot.y_dp + 6),
                        (col - 2 * pad).max(1),
                        self.px(slot.height_dp).max(1),
                    ),
                )?;
                Ok((env.new_global_ref(button)?, b.id.clone()))
            })?;
            controls.push((button, id));
        }
        if first {
            let at = self.blocks.first().map_or_else(
                || {
                    let now = time::now();
                    if (start..end).contains(&now) {
                        now
                    } else {
                        start + 9 * 3600
                    }
                },
                |b| b.span.start_utc(),
            );
            let anchor = (at - 3600).clamp(start, end);
            let parent = env.call_method(frame, "getParent", "()Landroid/view/ViewParent;", &[])?.l()?;
            let frame_top = env.call_method(frame, "getTop", "()I", &[])?.i()?
                + env.call_method(parent, "getTop", "()I", &[])?.i()?;
            env.call_method(
                self.scroll.as_obj(),
                "scrollTo",
                "(II)V",
                &[
                    JValue::Int(0),
                    JValue::Int((frame_top + self.px(timeline::scale(anchor - start))).max(0)),
                ],
            )?;
        }
        Ok(Some(controls))
    }
}

fn attach(
    env: &mut JNIEnv<'_>,
    parent: &JObject<'_>,
    view: &JObject<'_>,
    (x, y, width, height): (i32, i32, i32, i32),
) -> Result<()> {
    let params = env.new_object(
        "android/widget/FrameLayout$LayoutParams",
        "(II)V",
        &[JValue::Int(width), JValue::Int(height)],
    )?;
    env.call_method(
        &params,
        "setMargins",
        "(IIII)V",
        &[
            JValue::Int(x),
            JValue::Int(y),
            JValue::Int(0),
            JValue::Int(0),
        ],
    )?;
    env.call_method(
        parent,
        "addView",
        "(Landroid/view/View;Landroid/view/ViewGroup$LayoutParams;)V",
        &[JValue::Object(view), JValue::Object(&params)],
    )?;
    Ok(())
}
