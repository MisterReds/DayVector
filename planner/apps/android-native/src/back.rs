//! Translate both Android back APIs into an event on the owning window.
//! No re-entrant access to NativeActivity::instance from a Java callback.
use super::Result;
use jni::{
    objects::{GlobalRef, JClass, JObject, JValue},
    JNIEnv,
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
thread_local! {
    static WINDOWS:RefCell<Vec<Weak<Window>>>=const { RefCell::new(Vec::new()) };
}
pub(super) struct Window {
    activity: GlobalRef,
    handler: Option<GlobalRef>,
    pending: Cell<bool>,
}
pub(super) extern "system" fn pressed(env: JNIEnv, origin: JObject) {
    WINDOWS.with(|list| {
        for weak in list.borrow().iter() {
            let Some(w) = weak.upgrade() else {
                continue;
            };
            if env
                .is_same_object(w.activity.as_obj(), &origin)
                .unwrap_or(false)
                || w.handler
                    .as_ref()
                    .is_some_and(|v| env.is_same_object(v.as_obj(), &origin).unwrap_or(false))
            {
                w.pending.set(true);
                break;
            }
        }
    });
}
impl Window {
    pub(super) fn take(&self) -> bool {
        self.pending.replace(false)
    }
    pub(super) fn bind(env: &mut JNIEnv, a: &JObject) -> Result<Rc<Self>> {
        let sdk = env
            .get_static_field("android/os/Build$VERSION", "SDK_INT", "I")?
            .i()?;
        let handler = if sdk >= 33 {
            match modern(env, a) {
                Ok(handler) => Some(handler),
                Err(_) => {
                    let _ = env.exception_clear();
                    None
                }
            }
        } else {
            None
        };
        let active = Rc::new(Self {
            activity: env.new_global_ref(a)?,
            handler,
            pending: Cell::new(false),
        });
        WINDOWS.with(|list| {
            let mut list = list.borrow_mut();
            list.retain(|w| w.strong_count() > 0);
            list.push(Rc::downgrade(&active));
        });
        Ok(active)
    }
    pub(super) fn close(&self, env: &mut JNIEnv) -> Result<()> {
        if let Some(handler) = &self.handler {
            let dispatcher = env
                .call_method(
                    self.activity.as_obj(),
                    "getOnBackInvokedDispatcher",
                    "()Landroid/window/OnBackInvokedDispatcher;",
                    &[],
                )?
                .l()?;
            env.call_method(
                dispatcher,
                "unregisterOnBackInvokedCallback",
                "(Landroid/window/OnBackInvokedCallback;)V",
                &[JValue::Object(handler.as_obj())],
            )?;
        }
        Ok(())
    }
}
fn modern(env: &mut JNIEnv, a: &JObject) -> Result<GlobalRef> {
    let loader = env
        .call_method(a, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?
        .l()?;
    let name = env.new_string("org.misterreds.dayvector.BackHandler")?;
    let class = JClass::from(
        env.call_method(
            loader,
            "loadClass",
            "(Ljava/lang/String;)Ljava/lang/Class;",
            &[JValue::Object(&name)],
        )?
        .l()?,
    );
    env.register_native_methods(
        &class,
        &[jni::NativeMethod {
            name: "onBackInvoked".into(),
            sig: "()V".into(),
            fn_ptr: pressed as *const () as *mut _,
        }],
    )?;
    let handler = env.new_object(class, "()V", &[])?;
    let dispatcher = env
        .call_method(
            a,
            "getOnBackInvokedDispatcher",
            "()Landroid/window/OnBackInvokedDispatcher;",
            &[],
        )?
        .l()?;
    let held = env.new_global_ref(&handler)?;
    env.call_method(
        dispatcher,
        "registerOnBackInvokedCallback",
        "(ILandroid/window/OnBackInvokedCallback;)V",
        &[JValue::Int(0), JValue::Object(&handler)],
    )?;
    Ok(held)
}
