use super::super::Result;
use super::{
    add, button_text, checked, inflate, named_ref, new_view, set_text, view, visible, Action,
    Click, Ui,
};
use jni::{
    objects::{JObject, JValue},
    JNIEnv,
};
use planner_local_store::Store;
use planner_mod_contract::{ModPackage, Permission};
use std::{collections::BTreeSet, sync::Arc};

fn permission_label(permission: Permission) -> &'static str {
    match permission {
        Permission::TaskCard => "Показывать свою кнопку в карточке задачи",
        Permission::OwnAction => "Реагировать на нажатие своей кнопки",
        Permission::OwnWrite => "Записывать только свои поля в открытой задаче",
    }
}

fn short_permission(permission: Permission) -> &'static str {
    match permission {
        Permission::TaskCard => "кнопка в карточке",
        Permission::OwnAction => "действие кнопки",
        Permission::OwnWrite => "запись своих полей",
    }
}

impl Ui {
    pub fn import_start(&mut self,file:super::super::mod_file::Import) {
        self.mod_read=Some(std::rc::Rc::new(file));
        self.pending_mod = None;
        self.mod_rollback = None;
        self.mod_banner = "Открываю пакет…".into();
    }

    pub fn imported(&mut self, outcome: std::result::Result<ModPackage, &'static str>) {
        match outcome {
            Ok(package) => {
                self.mod_banner.clear();
                self.pending_mod = Some(Arc::new(package));
            }
            Err(message) => {
                self.pending_mod = None;
                self.mod_banner = message.into();
            }
        }
    }

    pub(super) fn build_mods(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        root: &JObject<'_>,
        store: &Store,
    ) -> Result<()> {
        let request = view(env, a, root, "mod_requests")?;
        let installed = view(env, a, root, "mod_installed")?;
        let install = view(env, a, root, "mod_install")?;
        let cancel = view(env, a, root, "mod_cancel")?;
        self.mod_message = Some(named_ref(env, a, root, "mod_message")?);
        self.mod_notice(env, &self.mod_banner)?;
        visible(env, &install, false)?;
        let has_prompt = self.pending_mod.is_some() || self.mod_rollback.is_some();
        let pick = view(env,a,root,"mod_open")?;
        let idle = !has_prompt && self.mod_read.is_none();
        visible(env,&pick,idle)?;
        if idle { self.bind(env,a,root,"mod_open",Action::ChooseLocal(super::local_pick_ui::Kind::Package))?; }
        visible(env, &cancel, has_prompt)?;
        if has_prompt {
            self.clicks.push(Click {
                button: env.new_global_ref(cancel)?,
                action: Action::CancelMod,
            });
        }
        if let Some(package) = &self.pending_mod {
            let manifest = package.manifest();
            let action = match store.preview_local_mod_import(manifest) {
                Ok(Some(current)) => {
                    self.mod_notice(env, &format!(
                        "Обновить {}: {} → {}?\nАвтор не проверен. Данные и действующие разрешения сохранятся.",
                        manifest.id(), current, manifest.version()
                    ))?;
                    button_text(env, &install, "Обновить")?;
                    Some(Action::UpdateMod(current))
                }
                Ok(None) => {
                    self.mod_notice(env, &format!(
                        "Установить {} · {}?\nАвтор не проверен. Выбери разрешения:",
                        manifest.id(), manifest.version()
                    ))?;
                    for &permission in manifest.requested_permissions() {
                        let check = inflate(env, a, "mod_permission")?;
                        set_text(env, &check, permission_label(permission))?;
                        add(env, &request, &check)?;
                        self.mod_choices.push((permission, env.new_global_ref(check)?));
                    }
                    Some(Action::InstallMod)
                }
                Err(e) => {
                    self.mod_notice(env, &format!("Нельзя обновить мод: {e}"))?;
                    None
                }
            };
            if let Some(action) = action {
                visible(env, &install, true)?;
                self.clicks.push(Click { button: env.new_global_ref(install)?, action });
            }
        } else if let Some((id, current, previous)) = &self.mod_rollback {
            self.mod_notice(env, &format!(
                "Вернуть {}: {} → {}?\nДанные сохранятся. Отозванные разрешения не вернутся.",
                id, current, previous
            ))?;
            button_text(env, &install, "Подтвердить откат")?;
            visible(env, &install, true)?;
            self.clicks.push(Click {
                button: env.new_global_ref(install)?,
                action: Action::RollbackMod(id.clone(), current.clone()),
            });
        }
        let mods = store.local_mods()?;
        if mods.is_empty() {
            self.mod_label(env, a, &installed, "Пока нет установленных модов.")?;
        }
        for item in mods {
            env.with_local_frame(30, |env| -> Result<()> {
                let info = format!(
                    "{} · {}\n{}",
                    item.id,
                    item.version,
                    if item.enabled {
                        "Включён"
                    } else {
                        "Отключён"
                    }
                );
                self.mod_label(env, a, &installed, &info)?;
                self.mod_button(
                    env,
                    a,
                    &installed,
                    if item.enabled {
                        "Отключить мод"
                    } else {
                        "Включить мод"
                    },
                    Action::SetModEnabled(item.id.clone(), !item.enabled),
                )?;
                if !has_prompt {
                    if let Some(previous) = store.previous_local_mod_version(&item.id)? {
                        self.mod_button(
                            env, a, &installed,
                            &format!("Вернуть версию {previous}"),
                            Action::PreviewModRollback(item.id.clone(), item.version.clone(), previous),
                        )?;
                    }
                }
                for p in item.requested {
                    if item.granted.contains(&p) {
                        self.mod_button(
                            env,
                            a,
                            &installed,
                            &format!("Отозвать: {}", short_permission(p)),
                            Action::RevokeMod(item.id.clone(), p),
                        )?;
                    } else {
                        self.mod_label(
                            env,
                            a,
                            &installed,
                            &format!("Не разрешено: {}", short_permission(p)),
                        )?;
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    pub(super) fn build_card_mods(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        root: &JObject<'_>,
        store: &Store,
        id: &str,
    ) -> Result<()> {
        let col = view(env, a, root, "task_mods")?;
        let buttons = store.local_mod_buttons(id)?;
        if buttons.is_empty() {
            return Ok(());
        }
        self.mod_label(env, a, &col, "Моды")?;
        for b in buttons {
            env.with_local_frame(24, |env| -> Result<()> {
                self.mod_label(env, a, &col, &b.id)?;
                let status = new_view(env, a, "android/widget/TextView")?;
                let status_ref = env.new_global_ref(&status)?;
                self.mod_button(
                    env,
                    a,
                    &col,
                    &b.label,
                    Action::RunMod {
                        id: b.id,
                        action: b.action,
                        message: status_ref,
                    },
                )?;
                if let Some(value) = b.value {
                    if value.as_bool() == Some(true) {
                        set_text(env, &status, "✓ Значение сохранено")?;
                    } else {
                        set_text(env, &status, "Есть сохранённое значение")?;
                    }
                }
                add(env, &col, &status)
            })?;
        }
        Ok(())
    }

    pub(super) fn mod_notice(&self, env: &mut JNIEnv<'_>, text: &str) -> Result<()> {
        if let Some(message) = &self.mod_message {
            set_text(env, message.as_obj(), text)?;
            visible(env, message.as_obj(), !text.is_empty())?;
        }
        Ok(())
    }

    pub(super) fn install_pending(&self, env: &mut JNIEnv<'_>, store: &mut Store) -> Result<()> {
        let package = self
            .pending_mod
            .as_ref()
            .ok_or("Нет пакета для установки.")?;
        let mut granted = BTreeSet::new();
        for (permission, view) in &self.mod_choices {
            if checked(env, view)? {
                granted.insert(*permission);
            }
        }
        store.add_local_mod(package.manifest_bytes(), &granted)
    }

    fn mod_button(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        parent: &JObject<'_>,
        text: &str,
        action: Action,
    ) -> Result<()> {
        let view = inflate(env, a, "task_row")?;
        button_text(env, &view, text)?;
        add(env, parent, &view)?;
        self.clicks.push(Click {
            button: env.new_global_ref(view)?,
            action,
        });
        Ok(())
    }

    fn mod_label(
        &self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        parent: &JObject<'_>,
        text: &str,
    ) -> Result<()> {
        let view = new_view(env, a, "android/widget/TextView")?;
        set_text(env, &view, text)?;
        env.call_method(&view, "setTextSize", "(F)V", &[JValue::Float(15.0)])?;
        add(env, parent, &view)
    }
}
