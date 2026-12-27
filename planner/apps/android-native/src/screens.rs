#[path="navigation_ui.rs"]
mod navigation_ui;
#[path="import_ui.rs"]
mod import_ui;
#[path="camera_ui.rs"]
mod camera_ui;
#[path="day_ui.rs"]
mod day_ui;
#[path="folder_auto.rs"]
mod folder_auto;
#[path="vault_ui.rs"]
mod vault_ui;
#[path = "chat_ui.rs"]
mod chat_ui;
#[path = "knowledge_ui.rs"]
mod knowledge_ui;
use planner_local_store::EntryFilter;
#[path = "calendar_ui.rs"]
mod calendar_ui;
#[path="dawn.rs"]
mod dawn;
#[path = "planning_ui.rs"]
mod planning_ui;
#[path = "editor_ui.rs"]
mod editor_ui;
use crate::startup::Start;
#[path = "local_pick_ui.rs"]
mod local_pick_ui;
#[path = "mod_ui.rs"]
mod mod_ui;
#[path = "portable_ui.rs"]
mod portable_ui;
#[path = "sync_ui.rs"]
mod sync_ui;
use super::{grid, local_activity, picker, sync_worker, time, Result};
use jni::{
    objects::{GlobalRef, JObject, JString, JValue},
    JNIEnv,
};
use planner_domain::{CardDraft, ChecklistDraft, TaskPlan, TimeSpan, Title};
use planner_local_store::{ConflictChoice, ConflictPreview, Store};
use planner_mod_contract::{ModPackage, Permission};
use std::{path::PathBuf, rc::Rc, sync::Arc};

fn received_plan_text(snapshot: &serde_json::Value) -> String {
    let mut lines = Vec::new();
    match &snapshot["deadline"] {
        serde_json::Value::Null => lines.push("Срок: не задан".to_owned()),
        d if d["kind"] == "date" => {
            lines.push(format!("Срок (дата): {}", d["date"].as_str().unwrap_or("неизвестно")));
        }
        d if d["kind"] == "date_time" => {
            let at = d["at_utc"].as_str().unwrap_or("неизвестно");
            let tz = d["display_tzid"].as_str().unwrap_or("неизвестная зона");
            lines.push(format!("Срок: {at} (UTC; зона ввода: {tz})"));
        }
        _ => lines.push("Срок: недоступен (неподдерживаемый формат)".to_owned()),
    }
    let blocks = snapshot["time_blocks"].as_array().cloned().unwrap_or_default();
    if blocks.is_empty() {
        lines.push("Время: блоков нет".to_owned());
    } else {
        lines.push("Время:".to_owned());
        for (index, block) in blocks.iter().enumerate() {
            let start = block["start_utc"].as_str().unwrap_or("?");
            let end = block["end_utc"].as_str().unwrap_or("?");
            let zone = block["display_tzid"].as_str().unwrap_or("неизвестная зона");
            lines.push(format!("  {}. {start} — {end} (UTC; зона: {zone})", index + 1));
        }
    }
    let items = snapshot["checklist"].as_array().cloned().unwrap_or_default();
    if items.is_empty() {
        lines.push("Чек-лист: пунктов нет".to_owned());
    } else {
        lines.push("Чек-лист:".to_owned());
        for item in items {
            let state = if item["done"].as_bool() == Some(true) { "✓" } else { "○" };
            lines.push(format!("  {state} {}", item["title"].as_str().unwrap_or("(без названия)")));
        }
    }
    lines.join("\n")
}

#[derive(Clone, Default, PartialEq)]
pub enum Page {
    #[default]
    Today,
    Chat,
    Day(i64),
    Week(i64),
    Month(i64),
    Notes(EntryFilter,String),
    Note(Option<String>),
    Categories,
    Filtered(bool,String),
    Inbox,
    Archive,
    Search(String),
    Overdue,
    Deadlines(i64),
    Children(String),
    Imported(i64),
    Settings,
    Trash,
    Drafts,
    Copy(String),
    Mods,
    Transfer,
    Vault,
    Import,
    Sync,
    Conflicts,
    Card(Option<String>),
    NewSubtask(String),
}
enum Action {
    ChooseLocal(local_pick_ui::Kind),
    ListOffset(usize),
    Chat(chat_ui::Command),
    OpenAssignment,
    Knowledge(knowledge_ui::Command),
    Quick,
    Gap(i64),
    Expand(GlobalRef),
    Reveal(GlobalRef,GlobalRef),
    ArchiveNew(String),
    Complete(String,bool),
    SetStart(Start),
    Navigate(Page),
    Search(GlobalRef),
    ToggleGrid,
    Push(Page),
    Back,
    Discard,
    Trash,
    Restore(String),
    Save,
    AddCheck,
    AddBlock,
    CalendarEvent,
    ReminderOptions,
    PickAlert(Option<u16>),
    AlertAccess,
    RepeatOptions(GlobalRef),
    Repeat(planning_ui::Rule, GlobalRef, GlobalRef),
    Pick(picker::Field),
    CreateSubtask(String),
    InstallMod,
    UpdateMod(String),
    PreviewModRollback(String, String, String),
    RollbackMod(String, String),
    Vault(vault_ui::Cmd),
    Import(import_ui::Cmd),
    Transfer(portable_ui::TransferAction),
    SaveSync,
    StartSync,
    ChooseChild(Rc<planner_local_store::ChildReview>, ConflictChoice, Vec<String>),
    ResolveConflict(Box<ConflictPreview>, ConflictChoice),
    CancelMod,
    SetModEnabled(String, bool),
    RevokeMod(String, Permission),
    RunMod {
        id: String,
        action: String,
        message: GlobalRef,
    },
}
struct Click {
    button: GlobalRef,
    action: Action,
}
struct Check {
    view: GlobalRef,
    id: Option<String>,
    title: String,
}
struct Card {
    id: Option<String>,
    parent_id: Option<String>,
    base: Option<TaskPlan>,
    title: GlobalRef,
    done: GlobalRef,
    note: GlobalRef,
    deadline: GlobalRef,
    start: GlobalRef,
    minutes: GlobalRef,
    project: GlobalRef,
    tags: GlobalRef,
    more: GlobalRef,
    split_repeats: GlobalRef,
    extra: Vec<planning_ui::Extra>,
    original_blocks: Vec<planner_domain::TimeBlock>,
    check_rows: GlobalRef,
    check_input: GlobalRef,
    error: GlobalRef,
    items: Vec<Check>,
    initial: Vec<String>,
    slot: String,
    status: GlobalRef,
    last_values: Vec<String>,
    checkpoint_at: std::time::Instant,
    discard_confirm: Option<Vec<String>>,
    alert: Option<u16>,
    saved_alert: Option<u16>,
    alert_button: GlobalRef,
    alert_options: GlobalRef,
}
#[derive(Default)]
pub struct Ui {
    camera: Option<camera_ui::Screen>,
    permission_button: Option<GlobalRef>,
    list_offset: usize,
    chat: chat_ui::Assistant,
    chat_views: Option<chat_ui::Views>,
    page: Page,
    refresh_at: i64,
    archive_new: Option<GlobalRef>,
    quick_root: Option<GlobalRef>,
    history: crate::navigation::History<(Page,navigation_ui::Position)>,
    page_scroll: Option<GlobalRef>,
    restore_y: i32,
    clicks: Vec<Click>,
    card: Option<Card>,
    note: Option<knowledge_ui::Editor>,
    picker: Option<picker::Picker>,
    grid: Option<grid::Grid>,
    grid_clicks: Vec<Click>,
    local_pick: Option<(local_pick_ui::Kind,Rc<super::chat_file::Selection>)>,
    mod_read: Option<Rc<super::mod_file::Import>>,
    pending_mod: Option<Arc<ModPackage>>,
    mod_rollback: Option<(String, String, String)>,
    mod_banner: String,
    mod_choices: Vec<(Permission, GlobalRef)>,
    mod_message: Option<GlobalRef>,
    vault: vault_ui::Screen,
    exchange: folder_auto::Auto,
    folder_badge: Option<folder_auto::Badge>,
    return_to_chat: Option<day_ui::ReturnToChat>,
    import: import_ui::Screen,
    transfer: portable_ui::Transfer,
    private_dir: PathBuf,
    sync_controls: Option<sync_ui::Controls>,
    sync_status: String,
    conflict_notice: String,
    sync_job: Option<Rc<sync_worker::Job>>,
}

pub fn fatal(env: &mut JNIEnv<'_>, clazz: jni::sys::jobject) -> Result<()> {
    let activity = local_activity(env, clazz)?;
    let view = new_view(env, &activity, "android/widget/TextView")?;
    set_text(
        env,
        &view,
        "Не удалось открыть хранилище. Перезапусти приложение.",
    )?;
    set_content(env, &activity, &view)
}

pub(super) fn new_view<'a>(
    env: &mut JNIEnv<'a>,
    activity: &JObject<'_>,
    class: &str,
) -> Result<JObject<'a>> {
    Ok(env.new_object(
        class,
        "(Landroid/content/Context;)V",
        &[JValue::Object(activity)],
    )?)
}
pub(super) fn set_text(env: &mut JNIEnv<'_>, view: &JObject<'_>, value: &str) -> Result<()> {
    let value = env.new_string(value)?;
    env.call_method(
        view,
        "setText",
        "(Ljava/lang/CharSequence;)V",
        &[JValue::Object(value.as_ref())],
    )?;
    Ok(())
}
pub(super) fn text(env: &mut JNIEnv<'_>, view: &GlobalRef) -> Result<String> {
    let v = env
        .call_method(view.as_obj(), "getText", "()Landroid/text/Editable;", &[])?
        .l()?;
    let s = JString::from(
        env.call_method(v, "toString", "()Ljava/lang/String;", &[])?
            .l()?,
    );
    let out = env.get_string(&s)?.into();
    Ok(out)
}
pub(super) fn set_bool(
    env: &mut JNIEnv<'_>,
    view: &JObject<'_>,
    method: &str,
    v: bool,
) -> Result<()> {
    env.call_method(view, method, "(Z)V", &[JValue::Bool(v.into())])?;
    Ok(())
}
pub(super) fn checked(env: &mut JNIEnv<'_>, view: &GlobalRef) -> Result<bool> {
    Ok(env
        .call_method(view.as_obj(), "isChecked", "()Z", &[])?
        .z()?)
}
pub(super) fn int(env: &mut JNIEnv<'_>, view: &JObject<'_>, method: &str, v: i32) -> Result<()> {
    env.call_method(view, method, "(I)V", &[JValue::Int(v)])?;
    Ok(())
}
fn visible(env: &mut JNIEnv<'_>, view: &JObject<'_>, yes: bool) -> Result<()> {
    int(env, view, "setVisibility", if yes { 0 } else { 8 })
}
fn add(env: &mut JNIEnv<'_>, parent: &JObject<'_>, view: &JObject<'_>) -> Result<()> {
    env.call_method(
        parent,
        "addView",
        "(Landroid/view/View;)V",
        &[JValue::Object(view)],
    )?;
    Ok(())
}
fn set_content(env: &mut JNIEnv<'_>, activity: &JObject<'_>, root: &JObject<'_>) -> Result<()> {
    env.call_method(
        activity,
        "setContentView",
        "(Landroid/view/View;)V",
        &[JValue::Object(root)],
    )?;
    Ok(())
}
fn resource(env: &mut JNIEnv<'_>, activity: &JObject<'_>, kind: &str, name: &str) -> Result<i32> {
    let res = env
        .call_method(
            activity,
            "getResources",
            "()Landroid/content/res/Resources;",
            &[],
        )?
        .l()?;
    let pkg = env
        .call_method(activity, "getPackageName", "()Ljava/lang/String;", &[])?
        .l()?;
    let name = env.new_string(name)?;
    let kind = env.new_string(kind)?;
    let id = env
        .call_method(
            res,
            "getIdentifier",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)I",
            &[
                JValue::Object(name.as_ref()),
                JValue::Object(kind.as_ref()),
                JValue::Object(&pkg),
            ],
        )?
        .i()?;
    if id == 0 {
        return Err("Android resource is missing".into());
    }
    Ok(id)
}
fn view<'a>(
    env: &mut JNIEnv<'a>,
    activity: &JObject<'_>,
    root: &JObject<'_>,
    name: &str,
) -> Result<JObject<'a>> {
    let id = resource(env, activity, "id", name)?;
    let obj = env
        .call_method(
            root,
            "findViewById",
            "(I)Landroid/view/View;",
            &[JValue::Int(id)],
        )?
        .l()?;
    if obj.is_null() {
        return Err("Android View is missing".into());
    }
    Ok(obj)
}
pub(super) fn inflate<'a>(
    env: &mut JNIEnv<'a>,
    activity: &JObject<'_>,
    name: &str,
) -> Result<JObject<'a>> {
    let id = resource(env, activity, "layout", name)?;
    let inflater = env
        .call_method(
            activity,
            "getLayoutInflater",
            "()Landroid/view/LayoutInflater;",
            &[],
        )?
        .l()?;
    Ok(env
        .call_method(
            inflater,
            "inflate",
            "(ILandroid/view/ViewGroup;)Landroid/view/View;",
            &[JValue::Int(id), JValue::Object(&JObject::null())],
        )?
        .l()?)
}
pub(super) fn named_ref(
    env: &mut JNIEnv<'_>,
    activity: &JObject<'_>,
    root: &JObject<'_>,
    name: &str,
) -> Result<GlobalRef> {
    let v = view(env, activity, root, name)?;
    Ok(env.new_global_ref(v)?)
}

pub(super) fn button_text(env: &mut JNIEnv<'_>, button: &JObject<'_>, title: &str) -> Result<()> {
    let value = env.new_string(title)?;
    for key in ["setTextOn", "setTextOff", "setText"] {
        env.call_method(
            button,
            key,
            "(Ljava/lang/CharSequence;)V",
            &[JValue::Object(value.as_ref())],
        )?;
    }
    Ok(())
}

impl Ui {
    pub fn start_page(&self) -> Page {
        match Start::load(&self.private_dir) {
            Start::Today => Page::Today,
            Start::Inbox => Page::Inbox,
        }
    }

    pub fn show(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        store: &Store,
        page: Page,
    ) -> Result<()> {
        let offset = if self.page==page {self.list_offset}else{0};
        self.show_at(env,a,store,page,navigation_ui::Position { offset, ..Default::default() })
    }
    fn show_at(&mut self,env:&mut JNIEnv,a:&JObject,store:&Store,page:Page,position:navigation_ui::Position) -> Result<()> {
        // Prepare complete replacement before detaching the existing page/draft.
        let mut next = Self {
            page: page.clone(),
            list_offset: position.offset,
            restore_y: position.scroll,
            chat: self.chat.clone(),
            history: self.history.clone(),
            mod_read: if page==Page::Mods {self.mod_read.clone()}else{None},
            pending_mod: if page==Page::Mods {self.pending_mod.clone()}else{None},
            mod_rollback: (page == Page::Mods).then(|| self.mod_rollback.clone()).flatten(),
            mod_banner: if page==Page::Mods {self.mod_banner.clone()}else{String::new()},
            private_dir: self.private_dir.clone(),
            import: if let Some(id)=position.receipt {
                store.import_receipt(id)?.map(import_ui::Screen::report).unwrap_or_default()
            }else if page==Page::Import {self.import.clone()}else{Default::default()},
            exchange: self.exchange.clone(),
            vault: if page==Page::Vault {self.vault.clone()} else {Default::default()},
            transfer: self.transfer.clone(),
            sync_status: self.sync_status.clone(),
            conflict_notice: self.conflict_notice.clone(),
            sync_job: self.sync_job.clone(),
            ..Default::default()
        };
        let layout = match page {
            Page::Chat => "chat",
            Page::Today | Page::Day(_) => "today",
            Page::Week(_) => "week",
            Page::Month(_) => "month",
            Page::Notes(_,_) => "notes",
            Page::Note(_) => "note",
            Page::Categories => "collection",
            Page::Filtered(_,_) => "inbox",
            Page::Inbox | Page::Archive | Page::Search(_) | Page::Overdue | Page::Deadlines(_)|Page::Children(_)|Page::Imported(_) => "inbox",
            Page::Card(_) | Page::NewSubtask(_) | Page::Copy(_) => "task",
            Page::Drafts | Page::Trash => "collection",
            Page::Settings => "settings",
            Page::Mods => "mods",
            Page::Vault => "vault",
            Page::Import => "import_tasks",
            Page::Transfer => "transfer",
            Page::Sync => "sync",
            Page::Conflicts => "conflicts",
        };
        let root = inflate(env, a, layout)?;
        if matches!(layout,"inbox"|"today"|"notes"|"settings"|"week"|"month"|"collection"|"import_tasks"|"task"){
            next.page_scroll=Some(named_ref(env,a,&root,if layout=="today"{"today_scroll"}else{"page_scroll"})?);
        }
        if matches!(page,Page::Today|Page::Day(_)|Page::Inbox|Page::Week(_)|Page::Month(_)){
            next.build_folder_badge(env,a,&root)?;
        }
        let quick=matches!(page,Page::Card(None)) && !matches!(self.page,Page::Drafts)
            && store.draft("new")?.is_none();
        if page==Page::Import {next.build_import(env,a,&root,store)?;} else if page==Page::Vault {
            next.build_vault(env,a,&root)?;
        } else if page==Page::Chat {
            next.chat.day = match self.page { Page::Day(at) => Some(at), Page::Chat|Page::Import => self.chat.day, _ => None };
            next.build_chat(env,a,&root,store)?;
        } else if let Page::Note(ref id)=page {
            next.note_editor(env,a,&root,store,id.as_deref())?;
        } else if matches!(page, Page::Card(_) | Page::NewSubtask(_) | Page::Copy(_)) {
            let (card_id, parent_id) = match page {
                Page::Copy(_) => (None,None),
                Page::Card(id) => (id, None),
                Page::NewSubtask(parent_id) => (None, Some(parent_id)),
                _ => unreachable!(),
            };
            next.build_card(env, a, &root, store, card_id, parent_id)?;
            if quick {
                dawn::sheet(env,a,&root,true)?;
                dawn::field(env,a,&root,"card_heading","Новая задача")?;
                let holder=env.new_global_ref(&root)?;
                next.quick_root=Some(holder.clone());
                next.bind(env,a,&root,"expand",Action::Expand(holder))?;
                next.bind(env,a,&root,"quick_due",Action::Pick(picker::Field::Deadline))?;
                next.bind(env,a,&root,"quick_time",Action::Pick(picker::Field::BlockStart))?;
                let group=named_ref(env,a,&root,"project_fields")?;
                let input=named_ref(env,a,&root,"project")?;
                next.bind(env,a,&root,"quick_project",Action::Reveal(group,input))?;
            } else {
                for key in ["quick_chips","expand"] {let v=view(env,a,&root,key)?; visible(env,&v,false)?;}
            }
            if let (Page::Day(at) | Page::Month(at) | Page::Week(at), Page::Card(None)) = (&self.page, &next.page) {
                let card = next.card.as_mut().ok_or("No task card")?;
                if card.last_values == card.initial {
                let label = time::format(*at)?;
                set_text(env, card.start.as_obj(), &format!("{} 09:00", &label[..10]))?;
                set_text(env, card.minutes.as_obj(), "30")?;
                if quick { dawn::field(env,a,&root,"quick_time",&format!("{} 09:00",&label[5..10]))?; }
                card.last_values = card.inputs(env)?;
                }
            }
        } else {
            let main=matches!(page,Page::Today|Page::Day(_)|Page::Inbox|Page::Search(_)|Page::Archive|Page::Filtered(_,_)|Page::Overdue|Page::Deadlines(_)|Page::Children(_)|Page::Imported(_));
            if main {
                next.bind(env,a,&root,"open_settings",Action::Push(Page::Settings))?;
                next.bind(env,a,&root,"nav_overdue",Action::Push(Page::Overdue))?;
            }
            let at=match &page {Page::Day(t)|Page::Week(t)|Page::Month(t)=>*t,_=>time::now()};
            next.bind(env,a,&root,"open_week",Action::Navigate(Page::Week(at)))?;
            next.bind(env,a,&root,"nav_notes",Action::Navigate(Page::Notes(EntryFilter::Active,String::new())))?;
            let create = if matches!(page,Page::Notes(_,_)) {Action::Push(Page::Note(None))}else{Action::Quick};
            next.bind(env,a,&root,"add_task",create)?;
            next.bind(env,a,&root,"nav_today",Action::Navigate(Page::Today))?;
            next.bind(env,a,&root,"nav_inbox",Action::Navigate(Page::Inbox))?;
            if main || matches!(page,Page::Week(_)|Page::Month(_)|Page::Categories) {
                let key=match page {Page::Week(_)|Page::Month(_)=>"open_week",Page::Today|Page::Day(_)=>"nav_today",_=>"nav_inbox"};
                let selected=view(env,a,&root,key)?;
                set_bool(env,&selected,"setSelected",true)?;
            }
            if matches!(page, Page::Drafts | Page::Trash | Page::Mods | Page::Sync | Page::Transfer) {
                next.bind(env, a, &root, "settings_back", Action::Back)?;
            }
            if let Page::Notes(filter,ref query)=page {
                let active=view(env,a,&root,"nav_notes")?;
                set_bool(env,&active,"setSelected",true)?;
                next.notes(env,a,&root,store,filter,query)?;
            } else if let Page::Month(at)=page {
                next.bind(env,a,&root,"open_settings",Action::Push(Page::Settings))?;
                next.bind(env,a,&root,"calendar_mode",Action::Navigate(Page::Week(at)))?;
                next.month(env,a,&root,store,at)?;
            } else if let Page::Week(at)=page {
                next.bind(env,a,&root,"calendar_mode",Action::Navigate(Page::Month(at)))?;
                next.bind(env,a,&root,"open_settings",Action::Push(Page::Settings))?;
                next.week(env,a,&root,store,at)?;
            } else if page==Page::Categories {
                next.categories(env,a,&root,store)?;
            } else if matches!(page, Page::Drafts | Page::Trash) {
                next.editor_lists(env,a,&root,store,page==Page::Trash)?;
            } else if page == Page::Settings {
                next.bind(env,a,&root,"settings_close",Action::Back)?;
                next.bind(env,a,&root,"open_import",Action::Push(Page::Import))?;
                next.bind(env,a,&root,"open_vault",Action::Push(Page::Vault))?;
                next.bind(env,a,&root,"notify_access",Action::AlertAccess)?;
                next.permission_button = Some(named_ref(env,a,&root,"notify_access")?);
                next.permission_label(env,a)?;
                next.bind(env,a,&root,"open_chat",Action::Push(Page::Chat))?;
                for (id, target) in [
                    ("sync_settings", Page::Sync),
                    ("data_transfer", Page::Transfer),
                    ("open_mods", Page::Mods),
                    ("open_trash", Page::Trash),
                    ("open_drafts", Page::Drafts),
                ] {
                    next.bind(env, a, &root, id, Action::Push(target))?;
                }
                let start = Start::load(&next.private_dir);
                for (id, choice) in [("start_today", Start::Today), ("start_inbox", Start::Inbox)] {
                    if choice == start {
                        let selected = view(env, a, &root, id)?;
                        set_bool(env, &selected, "setSelected", true)?;
                        set_bool(env, &selected, "setEnabled", false)?;
                    } else {
                        next.bind(env, a, &root, id, Action::SetStart(choice))?;
                    }
                }
            } else if page == Page::Sync {
                next.bind(env, a, &root, "data_transfer", Action::Push(Page::Transfer))?;
                next.build_sync(env, a, &root, store)?;
            } else if page == Page::Transfer {
                next.build_transfer(env, a, &root,store)?;
            } else if page == Page::Conflicts {
                next.build_conflicts(env, a, &root, store)?;
            } else if page == Page::Mods {
                next.build_mods(env, a, &root, store)?;
            } else if matches!(page, Page::Today | Page::Day(_)) {
                let now = time::now();
                next.bind(env,a,&root,"open_chat",Action::Push(Page::Chat))?;
                let actual = time::day(now)?;
                let today = if let Page::Day(at) = page { time::day(at)? } else { actual };
                next.refresh_at=now-now%60+60;
                let date = view(env, a, &root, "today_date")?;

                let title = view(env, a, &root, "day_title")?;
                let heading = if today == actual { "Сегодня" }
                    else if today.end_utc() == actual.start_utc() { "Вчера" }
                    else if today.start_utc() == actual.end_utc() { "Завтра" }
                    else { "План дня" };
                set_text(env, &title, heading)?;
                set_text(env, &date, &time::heading_date(today.start_utc())?)?;
                for (key, at) in [("day_prev",today.start_utc()-1), ("day_next",today.end_utc())] {
                    let day = time::day(at)?;
                    let to = if day == actual {Page::Today} else {Page::Day(day.start_utc())};
                    next.bind(env, a, &root, key, Action::Navigate(to))?;
                }
                let hidden = store.hidden_tasks()?;
                let blocks: Vec<_> = store.blocks_between(today)?.into_iter().filter(|b| !hidden.contains(&b.task_id)).collect();
                let all = view(env, a, &root, "today_all")?;
                next.day_links(env,a,&root)?;
                next.free_interval(env,a,&root,store,today,now,&blocks)?;
                let planned:std::collections::HashSet<_>=blocks.iter().map(|b| &b.task_id).collect();
                let done=if planned.is_empty(){0}else{store.done_in_window(today)?};
                dawn::field(env,a,&root,"day_count",&if planned.is_empty(){String::new()}else{format!("{done} из {} готово",planned.len())})?;
                for name in ["day_count","day_progress"]{
                    let el=view(env,a,&root,name)?;
                    visible(env,&el,!planned.is_empty())?;
                }
                dawn::progress(env,a,&root,"day_progress",100*done/planned.len().max(1))?;
                let empty = view(env, a, &root, "today_empty")?;
                visible(env, &empty, blocks.is_empty())?;

                let mut visuals = Vec::new();
                let (first,limit)=next.page_controls(env,a,&all,blocks.len(),36)?;
                if today==actual {
                    if let Some(item)=store.day_item(today,now)?{
                        let visible_first=blocks.get(first).is_some_and(|block|
                            block.task_id==item.id && block.span.start_utc()==item.at && item.ends==Some(block.span.end_utc()));
                        if !visible_first {
                            next.day_focus(env,a,&root,item,now,today)?;
                        }
                    }
                }
                for b in blocks.iter().skip(first).take(limit) {
                    if let Some(t)=store.agenda_line(&b.task_id)? {
                        let label = format!(
                            "{}–{}  {}{}",
                            time::clock(b.span.start_utc())?,
                            time::clock(b.span.end_utc())?,
                            if t.done { "✓  " } else { "" },
                            t.title
                        );
                        env.with_local_frame(24, |env| {
                            let mut info=t.project.clone();
                            if t.total>0{
                                if !info.is_empty(){info.push_str("  /  ");}
                                info.push_str(&format!("{} из {} пунктов",t.checked,t.total));
                            }
                            if let Some(at)=t.deadline.filter(|_|!t.done){
                                if !info.is_empty(){info.push('\n');}
                                let when=if at>=today.start_utc() && at<today.end_utc(){
                                    format!("до {}",time::clock(at)?)
                                }else{time::short_date(at)?};
                                let label=if at<now{"Просрочено"}else{"Срок"};
                                info.push_str(&format!("{label} · {when}"));
                            }
                            next.agenda(env,a,&all,(&b.task_id,&t).into(),Some(b),&info,now,None)
                        })?;
                        visuals.push(grid::Block {
                            id: b.task_id.clone(),
                            label,
                            title: format!("{}{}", if t.done { "✓ " } else { "" }, t.title),
                            span: b.span,
                        });
                    }
                }
                // An empty 24-hour grid would auto-scroll past the explanation.
                // Keep the first action and any overdue cards in the viewport.
                if !visuals.is_empty() && blocks.len()<=limit {
                    let toggle = view(env, a, &root, "day_view")?;
                    visible(env, &toggle, true)?;
                    next.bind(env, a, &root, "day_view", Action::ToggleGrid)?;
                    next.grid = Some(grid::Grid::new(env, a, &root, today, visuals)?);
                }
                let deadlines=dawn::loose_deadlines(store,today,now,&blocks)?;
                let due_button=view(env,a,&root,"day_due")?;
                visible(env,&due_button,!deadlines.is_empty())?;
                if !deadlines.is_empty(){
                    let label=if today==actual{"Срок сегодня"}else{"Срок на этот день"};
                    button_text(env,&due_button,&format!("{label}   ·   {}",deadlines.len()))?;
                    next.bind(env,a,&root,"day_due",Action::Push(Page::Deadlines(today.start_utc())))?;
                    let due=view(env,a,&root,"due_tasks")?;
                    for (id,stamp) in deadlines.iter().take(4){
                        if let Some(t)=store.agenda_line(id)?{
                            env.with_local_frame(24,|env|next.agenda(env,a,&due,(id,&t).into(),None,&format!("До {}",time::clock(*stamp)?),now,None))?;
                        }
                    }
                }
                let (missed,overdue) = if today==actual {store.missed_summary(now,today)?}else{(0,Vec::new())};
                let column = view(env, a, &root, "overdue_tasks")?;
                let overdue_button=view(env,a,&root,"nav_overdue")?;
                button_text(env,&overdue_button,&format!("Просрочено   ·   {missed}"))?;
                visible(env,&overdue_button,missed>0)?;
                for (id,at) in overdue {
                    if let Some(t)=store.agenda_line(&id)? {
                        env.with_local_frame(24, |env| {
                            next.agenda(env,a,&column,(&id,&t).into(),None,&time::short_date(at)?,now,None)
                        })?;
                    }
                }
            } else {
                if page == Page::Inbox {
                    next.archive_new = Some(named_ref(env,a,&root,"archive_new")?);
                }
                next.bind(env,a,&root,"open_filters",Action::Navigate(Page::Categories))?;
                let labels=store.labels()?;
                let search = view(env, a, &root, "search_bar")?;
                let switch = view(env, a, &root, "archive_switch")?;
                let show=view(env,a,&root,"show_search")?;
                let searchable=!matches!(page,Page::Overdue|Page::Filtered(_,_)|Page::Deadlines(_)|Page::Children(_)|Page::Imported(_));
                visible(env,&show,searchable)?;
                if searchable {
                    let group=env.new_global_ref(&search)?;
                    let editor=named_ref(env,a,&root,"search_text")?;
                    next.bind(env,a,&root,"show_search",Action::Reveal(group,editor))?;
                    visible(env,&search,matches!(page,Page::Search(_)))?;
                }
                let hidden = store.hidden_tasks()?;
                let tasks: Vec<_> = store.tasks()?.into_iter().filter(|t| !hidden.contains(&t.id)).collect();
                let mut progress = std::collections::HashMap::<&str, (usize, usize)>::new();
                for t in &tasks {
                    if let Some(parent) = t.parent_id.as_deref() {
                        let counts = progress.entry(parent).or_default();
                        counts.0 += usize::from(t.done);
                        counts.1 += 1;
                    }
                }
                let items = if matches!(page,Page::Deadlines(_)|Page::Children(_)|Page::Imported(_)){
                    visible(env,&search,false)?;
                    button_text(env,&switch,"‹  Назад")?;
                    next.bind(env,a,&root,"archive_switch",Action::Back)?;
                    if let Page::Deadlines(day)=page{
                        let by_id:std::collections::HashMap<_,_>=tasks.iter().map(|t|(&t.id,t)).collect();
                        let span=time::day(day)?;
                        dawn::loose_deadlines(store,span,time::now(),&store.blocks_between(span)?)?.into_iter().filter_map(|(id,_)|by_id.get(&id).map(|t|(*t).clone())).collect()
                    }else if let Page::Imported(run)=page{
                        let ids=store.imported_ids(run)?;
                        tasks.iter().filter(|t|ids.contains(&t.id)).cloned().collect()
                    }else if let Page::Children(ref id)=page{
                        tasks.iter().filter(|t|t.parent_id.as_ref()==Some(id)).cloned().collect()
                    }else{vec![]}
                }else if let Page::Filtered(tag,ref name)=page {
                    visible(env,&search,false)?;
                    button_text(env,&switch,"Сбросить")?;
                    next.bind(env,a,&root,"archive_switch",Action::Navigate(Page::Inbox))?;
                    let key=name.to_lowercase();
                    tasks.iter().rev().filter(|task|labels.get(&task.id).is_some_and(|l|
                        if tag { l.tags.iter().any(|v|v.to_lowercase()==key) } else { l.project.to_lowercase()==key }
                    )).cloned().collect()
                } else if page == Page::Overdue {
                    visible(env, &search, false)?;
                    visible(env, &switch, false)?;
                    store.overdue(time::now())?.into_iter().rev().filter(|t| !hidden.contains(&t.id)).collect::<Vec<_>>()
                } else {
                    let query = if let Page::Search(q) = &page { q.as_str() } else { "" };
                    let editor = named_ref(env, a, &root, "search_text")?;
                    set_text(env, editor.as_obj(), query)?;
                    next.bind(env, a, &root, "search_go", Action::Search(editor))?;
                    let (caption, destination) = match page {
                        Page::Search(_) => ("Сбросить", Page::Inbox),
                        Page::Archive => ("Открытые", Page::Inbox),
                        _ => ("Готовые", Page::Archive),
                    };
                    button_text(env, &switch, caption)?;
                    next.bind(env, a, &root, "archive_switch", Action::Navigate(destination))?;
                    let query = query.to_lowercase();
                    tasks.iter().filter(|t|
                        crate::filters::matches(&query,page==Page::Archive,t.done,t.parent_id.is_some(),&t.title,&t.body_md)
                    ).rev().cloned().collect()
                };
                let title = view(env, a, &root, "list_title")?;
                let empty = view(env, a, &root, "inbox_empty")?;
                let column = view(env, a, &root, "inbox_tasks")?;
                if page == Page::Overdue {
                    set_text(env, &title, "Просрочено")?;
                    set_text(env, &empty, "Нет просроченных задач")?;
                }
                if let Page::Filtered(tag,ref name)=page {
                    let caption=if tag { format!("#{name}") } else {name.clone()};
                    set_text(env,&title,&caption)?;
                    set_text(env,&empty,"Нет задач с таким фильтром.")?;
                }
                if let Page::Deadlines(day)=page{
                    let date=time::format(day)?;
                    set_text(env,&title,&format!("Сроки · {}.{}",&date[8..10],&date[5..7]))?;
                    set_text(env,&empty,"Нет открытых задач со сроком на этот день.")?;
                }
                if matches!(page,Page::Imported(_)){
                    set_text(env,&title,"После импорта")?;
                    set_text(env,&empty,"Нет доступных задач из этого переноса. Проверь корзину.")?;
                }
                if matches!(page,Page::Children(_)){
                    set_text(env,&title,"Подзадачи")?;
                    set_text(env,&empty,"В этой задаче пока нет подзадач.")?;
                }
                if page == Page::Archive {
                    set_text(env, &title, "Завершённые")?;
                    set_text(env, &empty, "Завершённых задач пока нет.")?;
                } else if matches!(page, Page::Search(_)) {
                    set_text(env, &title, &format!("Найдено: {}", items.len()))?;
                    set_text(env, &empty, "Совпадений нет. Попробуй другое слово.")?;
                }
                visible(env, &empty, items.is_empty())?;
                let schedule = store.schedule_summary()?;
                let deadlines = store.task_deadlines()?;
                const PAGE_SIZE: usize = 60;
                let count=items.len();
                let (start,_) = next.page_controls(env,a,&column,count,PAGE_SIZE)?;
                for t in items.into_iter().skip(start).take(PAGE_SIZE) {
                    env.with_local_frame(24, |env| {
                        let mut stamp = String::new();
                        if let Some(&(start, count)) = schedule.get(&t.id) {
                            let date = time::local(start)?;
                            stamp = format!("{:02}.{:02}.{}  ·  {}", date.tm_mday,
                                date.tm_mon + 1, date.tm_year + 1900, time::clock(start)?);
                            if count > 1 {
                                stamp.push_str(&format!("  ·  ещё {}", count - 1));
                            }
                        }
                        let mut details = Vec::new();
                        if !stamp.is_empty(){ details.push(stamp); }
                        if let Some(&at)=deadlines.get(&t.id){
                            details.push(format!("Срок · {}",time::short_date(at)?));
                        }
                        if let Some(parent) = t.parent_id.as_ref().and_then(|id| tasks.iter().find(|p| &p.id == id)) {
                            details.push(format!("В задаче «{}»", parent.title));
                        }
                        if let Some((done, total)) = progress.get(t.id.as_str()) {
                            details.push(format!("Подзадачи · {done} из {total}"));
                        }
                        next.agenda(env,a,&column,(&t).into(),None,&details.join("\n"),time::now(),labels.get(&t.id))?;
                        Result::<()>::Ok(())
                    })?;
                }
                if count>PAGE_SIZE { next.page_controls(env,a,&column,count,PAGE_SIZE)?; }
            }
        }
        // Do not steal autofocus to the first field and open IME on navigation.
        set_bool(env, &root, "setFocusableInTouchMode", true)?;
        env.call_method(&root, "requestFocus", "()Z", &[])?;
        if self.page==Page::Vault || self.page==Page::Chat || self.card.is_some() || self.note.is_some() || matches!(self.page, Page::Notes(_,_) | Page::Search(_) | Page::Inbox) { dawn::hide_keyboard(env,a)?; }
        if quick {dawn::overlay(env,a,&root)?;}else{set_content(env,a,&root)?;}
        if next.page!=Page::Mods {self.close_mod(env);}
        *self = next;
        Ok(())
    }

    pub fn push_page(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        store: &Store,
        page: Page,
    ) -> Result<()> {
        let previous = (self.page.clone(),self.position(env)?);
        self.show(env, a, store, page)?;
        self.history.push(previous);
        Ok(())
    }

    pub fn pop_page(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        store: &Store,
    ) -> Result<()> {
        let mut history = self.history.clone();
        if let Some((page,position)) = history.pop() {
            self.show_at(env, a, store, page, position)?;
            self.history = history;
        } else {
            self.show(env,a,store,self.start_page())?;
        }
        Ok(())
    }

    pub fn return_after_save(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        store: &Store,
        force_inbox: bool,
    ) -> Result<()> {
        if force_inbox {
            self.show(env, a, store, Page::Inbox)?;
            self.history = Default::default();
        } else {
            self.pop_page(env, a, store)?;
        }
        Ok(())
    }

    fn bind(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        root: &JObject<'_>,
        id: &str,
        action: Action,
    ) -> Result<()> {
        self.clicks.push(Click {
            button: named_ref(env, a, root, id)?,
            action,
        });
        Ok(())
    }

    fn row(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        column: &JObject<'_>,
        title: &str,
        id: String,
    ) -> Result<()> {
        let button = inflate(env, a, "task_row")?;
        button_text(env, &button, title)?;
        add(env, column, &button)?;
        self.clicks.push(Click {
            button: env.new_global_ref(button)?,
            action: Action::Push(Page::Card(Some(id))),
        });
        Ok(())
    }

    fn build_card(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        root: &JObject<'_>,
        store: &Store,
        id: Option<String>,
        parent_id: Option<String>,
    ) -> Result<()> {
        self.bind(env,a,root,"add_block",Action::AddBlock)?;
        self.bind(env,a,root,"alert_button",Action::ReminderOptions)?;
        self.bind(env,a,root,"alert_access",Action::AlertAccess)?;
        self.permission_button=Some(named_ref(env,a,root,"alert_access")?);
        for (key,minutes) in [("alert_none",None),("alert_now",Some(0)),("alert_5",Some(5)),("alert_10",Some(10)),("alert_15",Some(15)),("alert_30",Some(30)),("alert_60",Some(60)),("alert_1440",Some(1440))]{
            self.bind(env,a,root,key,Action::PickAlert(minutes))?;
        }
        self.bind(env,a,root,"calendar_event",Action::CalendarEvent)?;
        let options = named_ref(env, a, root, "repeat_options")?;
        let count = named_ref(env, a, root, "repeat_count")?;
        self.bind(env, a, root, "repeat_toggle", Action::RepeatOptions(options.clone()))?;
        for (key, cadence) in [
            ("repeat_daily", planning_ui::Rule::Fixed(time::Cadence::Daily)),
            ("repeat_weekdays", planning_ui::Rule::Fixed(time::Cadence::Weekdays)),
            ("repeat_weekly", planning_ui::Rule::Fixed(time::Cadence::Weekly)),
            ("repeat_days", planning_ui::Rule::Selected),
            ("repeat_interval", planning_ui::Rule::Interval),
        ] {
            self.bind(env, a, root, key, Action::Repeat(cadence, count.clone(), options.clone()))?;
        }
        self.bind(env, a, root, "save_task", Action::Save)?;
        self.bind(env, a, root, "discard_card", Action::Discard)?;
        if id.is_some() {
            let trash = view(env,a,root,"trash_card")?;
            visible(env,&trash,true)?;
            self.bind(env,a,root,"trash_card",Action::Trash)?;
        }
        self.bind(
            env,
            a,
            root,
            "leave_card",
            Action::Back,
        )?;
        self.bind(env, a, root, "check_add", Action::AddCheck)?;
        if let Some(parent_id) = parent_id.as_ref() {
            let parent = store.task_plan(parent_id)?;
            let label = view(env, a, root, "task_parent")?;
            set_text(env, &label, &format!("Подзадача: {}", parent.task.title))?;
            visible(env, &label, true)?;
        }
        if id.is_some() {
            let hidden = store.hidden_tasks()?;
            let all = store.tasks()?;
            let children: Vec<_> = all
                .iter()
                .filter(|task| !hidden.contains(&task.id) && task.parent_id.as_deref() == id.as_deref())
                .collect();
            let heading = view(env, a, root, "subtasks_heading")?;
            visible(env, &heading, true)?;
            if !children.is_empty() {
                let done = children.iter().filter(|child| child.done).count();
                set_text(env, &heading, &format!("Подзадачи: {done}/{}", children.len()))?;
            }
            let rows = view(env, a, root, "subtask_rows")?;
            if children.len()>40{
                let link=inflate(env,a,"task_row")?;
                button_text(env,&link,&format!("Все подзадачи · {}  ›",children.len()))?;
                add(env,&rows,&link)?;
                self.clicks.push(Click{button:env.new_global_ref(link)?,action:Action::Push(Page::Children(id.clone().unwrap()))});
            }
            for child in children.into_iter().take(40) {
                let label = if child.done {
                    format!("✓  {}", child.title)
                } else {
                    child.title.clone()
                };
                self.row(env, a, &rows, &label, child.id.clone())?;
            }
            let button = view(env, a, root, "add_subtask")?;
            visible(env, &button, true)?;
            self.clicks.push(Click {
                button: env.new_global_ref(button)?,
                action: Action::CreateSubtask(id.clone().unwrap()),
            });
        }
        self.bind(
            env,
            a,
            root,
            "pick_deadline",
            Action::Pick(picker::Field::Deadline),
        )?;
        self.bind(
            env,
            a,
            root,
            "pick_block",
            Action::Pick(picker::Field::BlockStart),
        )?;
        let get = |env: &mut JNIEnv<'_>, name| named_ref(env, a, root, name);
        let mut card = Card {
            id: id.clone(),
            parent_id,
            base: None,
            title: get(env, "task_title")?,
            done: get(env, "task_done")?,
            note: get(env, "task_note")?,
            deadline: get(env, "task_deadline")?,
            start: get(env, "block_start")?,
            minutes: get(env, "block_minutes")?,
            original_blocks: Vec::new(),
            project: get(env,"project")?,
            tags: get(env,"tags")?,
            more: get(env,"more_blocks")?,
            split_repeats: get(env, "split_repeats")?,
            extra: Vec::new(),
            check_rows: get(env, "check_rows")?,
            check_input: get(env, "check_input")?,
            error: get(env, "card_error")?,
            items: Vec::new(),
            initial: Vec::new(),
            slot: match &self.page {
                Page::Copy(slot) => slot.clone(),
                Page::Card(Some(id)) => format!("edit:{id}"),
                Page::NewSubtask(id) => format!("child:{id}"),
                _ => "new".into(),
            },
            last_values: Vec::new(),
            status: get(env,"draft_status")?,
            checkpoint_at: std::time::Instant::now(),
            discard_confirm: None,
            alert:None, saved_alert:None,
            alert_button:get(env,"alert_button")?,
            alert_options:get(env,"alert_options")?,
        };
        if let Some(id) = id {
            let old = store.task_plan(&id)?;
            card.saved_alert=store.reminder(&id)?;
            card.alert=card.saved_alert;
            if let Some(l)=store.labels()?.get(&id){
                set_text(env,card.project.as_obj(),&l.project)?;
                set_text(env,card.tags.as_obj(),&l.tags.join(", "))?;
            }
            let blocks=store.task_blocks(&id)?;
            for block in blocks.iter().skip(1){
                let start=time::format(block.span.start_utc())?;
                let minutes=((block.span.end_utc()-block.span.start_utc())/60).to_string();
                env.with_local_frame(32,|env|card.extra(env,a,&start,&minutes,false))?;
            }
            card.original_blocks=blocks;
            card.parent_id = old.task.parent_id.clone();
            if let Some(parent_id) = card.parent_id.as_ref() {
                let parent = store.task_plan(parent_id)?;
                let label = view(env, a, root, "task_parent")?;
                set_text(env, &label, &format!(
                    "Подзадача: {}\nДля обмена правками сервер должен поддерживать обновление подзадач.",
                    parent.task.title
                ))?;
                visible(env, &label, true)?;
            }
            card.base = Some(old.clone());
            if let Some(parent_id) = old.task.parent_id.as_deref() {
                let heading = view(env, a, root, "received_plan_heading")?;
                let body = view(env, a, root, "received_plan_body")?;
                let text = match store.received_subtask_snapshot(&id, parent_id)? {
                    Some(snapshot) => received_plan_text(&snapshot),
                    None => "Полный снимок для этой связи не получен или связь изменилась.".to_owned(),
                };
                set_text(env, &body, &text)?;
                visible(env, &heading, true)?;
                visible(env, &body, true)?;
            }
            set_text(env, card.title.as_obj(), &old.task.title)?;
            set_text(env, card.note.as_obj(), &old.task.body_md)?;
            if old.task.body_md.contains("https://") || old.task.body_md.contains("http://") {
                let preview = view(env, a, root, "task_saved_links")?;
                set_text(env, &preview, &old.task.body_md)?;
                visible(env, &preview, true)?;
            }
            set_bool(env, card.done.as_obj(), "setChecked", old.task.done)?;
            if let Some(d) = old.deadline_utc {
                set_text(env, card.deadline.as_obj(), &time::format(d)?)?;
            }
            if let Some(b) = old.block {
                set_text(env, card.start.as_obj(), &time::format(b.span.start_utc())?)?;
                set_text(
                    env,
                    card.minutes.as_obj(),
                    &((b.span.end_utc() - b.span.start_utc()) / 60).to_string(),
                )?;
            }
            self.build_card_mods(env, a, root, store, &id)?;
            for i in old.checklist {
                env.with_local_frame(16, |env| {
                    card.add_check(env, a, Some(i.id), i.title, i.done)
                })?;
            }
        }
        if let Some(id)=card.id.as_deref() {
            if let Some(review)=store.child_review(id)? {
                let heading=view(env,a,root,"received_plan_heading")?;
                set_text(env,&heading,"Конфликт подзадачи. Выбери версию всей карточки.")?;
                let describe=|v:&serde_json::Value| format!("{} · {}\n{}\n{}",
                    v["title"].as_str().unwrap_or_default(),
                    if v["done"]==true || v["status"]=="done" {"выполнено"} else {"открыто"},
                    v["body_md"].as_str().unwrap_or_default(),received_plan_text(v));
                let body=view(env,a,root,"received_plan_body")?;
                set_text(env,&body,&format!("Моя версия\n{}\n\nС сервера (версия {})\n{}",
                    describe(&review.local),review.server["version"],describe(&review.server)))?;
                let shown=Rc::new(review);
                let inputs=card.inputs(env)?;
                for (key,choice) in [("child_keep",ConflictChoice::KeepLocalEdit),("child_take",ConflictChoice::TakeServer)] {
                    let button=view(env,a,root,key)?;
                    visible(env,&button,true)?;
                    self.bind(env,a,root,key,Action::ChooseChild(shown.clone(),choice,inputs.clone()))?;
                }
            } else if store.child_resave_needed(id)? {
                let heading=view(env,a,root,"received_plan_heading")?;
                set_text(env,&heading,"После обновления проверь поля и сохрани карточку заново. Без полной версии правка останется на устройстве.")?;
            }
        }
        card.initial = card.inputs(env)?;
        card.recover(env,a,store)?;
        self.card = Some(card);
        self.permission_label(env,a)?;
        Ok(())
    }

    pub fn tick(&mut self, env: &mut JNIEnv<'_>, a: &JObject<'_>, store: &mut Store) -> Result<()> {
        self.restore_scroll(env)?;
        if self.camera.is_some() {
            return self.poll_camera(env,a,store);
        }
        if self.refresh_at>0 && time::now()>=self.refresh_at {
            self.refresh_at=time::now()+60;
            if self.grid.as_ref().is_none_or(|g|g.at_top(env).unwrap_or(false) && !g.showing(env).unwrap_or(true)){
                let position=self.position(env)?;
                self.show_at(env,a,store,self.page.clone(),position)?;
            }
        }
        if let Some(note)=self.note.as_mut(){ note.checkpoint(env,store,false)?; }
        self.poll_local_file(env,a,store)?;
        self.poll_import(env,a,store)?;
        self.poll_vault(env,a,store)?;
        self.poll_exchange(env,a,store)?;
        self.folder_hint(env)?;
        self.poll_chat(env,a,store)?;
        self.update_chat_link(env)?;
        self.poll_sync(env, a, store)?;
        self.poll_transfer(env, a, store)?;
        if let Some(picker) = self.picker.as_ref() {
            if picker.check(env)? {
                self.picker = None;
                if let (Some(root),Some(card))=(&self.quick_root,&self.card){
                    if !text(env,&card.start)?.is_empty() && text(env,&card.minutes)?.is_empty(){
                        set_text(env,card.minutes.as_obj(),"30")?;
                    }
                    dawn::sheet(env,a,root.as_obj(),false)?;
                    self.quick_root=None;
                }
            }
            return Ok(());
        }
        if let Some(card) = self.card.as_mut() {
            if let Some(dialog)=card.extra_action(env,a)? {self.picker=Some(dialog); return Ok(());}
            card.checkpoint(env,store,false)?;
        }
        if let Some(grid) = self.grid.as_mut() {
            if let Some(rows) = grid.rows(env, a)? {
                self.grid_clicks = rows
                    .into_iter()
                    .map(|(button, id)| Click {
                        button,
                        action: Action::Push(Page::Card(Some(id))),
                    })
                    .collect();
            }
        }
        // Check only visible actions; no database work or JNI allocations while idle.
        for b in self.clicks.iter().chain(&self.grid_clicks) {
            if !checked(env, &b.button)? {
                continue;
            }
            set_bool(env, b.button.as_obj(), "setChecked", false)?;
            if matches!(&b.action, Action::Push(_) | Action::CreateSubtask(_)) {
                if let Some(card) = &self.card {
                    if card.inputs(env)? != card.initial {
                        return set_text(env, card.error.as_obj(), "Сначала сохрани изменения в этой задаче.");
                    }
                }
            }
            match &b.action {
                Action::OpenAssignment=>self.open_assignment(env,a,store)?,
                Action::Chat(command)=>{let c=*command; self.chat_command(env,a,store,c)?;}
                Action::Knowledge(command)=>{
                    let command=command.clone();
                    self.knowledge_command(env,a,store,&command)?;
                }
                Action::Gap(start)=>{
                    let start=*start;
                    let available=store.draft("new")?.is_none();
                    self.push_page(env,a,store,Page::Card(None))?;
                    if available{
                        if let Some(card)=self.card.as_mut(){
                            set_text(env,card.start.as_obj(),&time::format(start)?)?;
                            set_text(env,card.minutes.as_obj(),"30")?;
                            if let Some(root)=self.quick_root.as_ref(){
                                dawn::field(env,a,root.as_obj(),"quick_time",&format!("{} · 30 мин",time::clock(start)?))?;
                            }
                            card.last_values=card.inputs(env)?;
                        }
                    }
                }
                Action::Quick=>self.push_page(env,a,store,Page::Card(None))?,
                Action::Expand(root)=>{dawn::sheet(env,a,root.as_obj(),false)?; self.quick_root=None;},
                Action::Reveal(group,input)=>{
                    visible(env,group.as_obj(),true)?;
                    dawn::focus(env,a,input.as_obj())?;
                }
                Action::ArchiveNew(id)=>{
                    store.trash_local(id)?;
                    self.show(env,a,store,Page::Inbox)?;
                }
                Action::Complete(id,done)=>{
                    if let Err(e)=store.set_completed(id,*done){
                        let message=env.new_string(e.to_string())?;
                        let toast=env.call_static_method("android/widget/Toast","makeText","(Landroid/content/Context;Ljava/lang/CharSequence;I)Landroid/widget/Toast;",&[JValue::Object(a),JValue::Object(&message),JValue::Int(1)])?.l()?;
                        env.call_method(&toast,"show","()V",&[])?;
                    } else {let position=self.position(env)?; self.show_at(env,a,store,self.page.clone(),position)?;}
                }
                Action::SetStart(choice) => {
                    if choice.save(&self.private_dir).is_ok() {
                        self.show(env, a, store, Page::Settings)?;
                    } else {
                        let root = env.call_method(a, "getWindow", "()Landroid/view/Window;", &[])?.l()?;
                        let decor = env.call_method(&root, "getDecorView", "()Landroid/view/View;", &[])?.l()?;
                        let error = view(env, a, &decor, "settings_error")?;
                        set_text(env, &error, "Не удалось сохранить выбор. Проверь свободное место.")?;
                    }
                }
                Action::ToggleGrid => {
                    if let Some(grid) = self.grid.as_mut() {
                        let shown = grid.toggle(env)?;
                        button_text(env, b.button.as_obj(), if shown { "Списком" } else { "По часам" })?;
                    }
                }
                Action::ListOffset(offset) => {
                    self.list_offset=*offset;
                    self.show(env,a,store,self.page.clone())?;
                }
                Action::Search(editor) => {
                    self.list_offset=0;
                    let query = text(env, editor)?.trim().to_owned();
                    let to = if query.is_empty() { Page::Inbox } else { Page::Search(query) };
                    self.show(env, a, store, to)?;
                    self.history = Default::default();
                }
                Action::Navigate(page) => {
                    let page = page.clone();
                    if self.page == Page::Transfer && page != Page::Transfer {
                        self.clear_transfer_preview(env);
                    }
                    self.show(env, a, store, page)?;
                    self.history = Default::default();
                }
                Action::Push(page) => {
                    self.push_page(env, a, store, page.clone())?;
                }
                Action::Back => self.system_back(env,a,store)?,
                Action::Discard => {
                    let card=self.card.as_mut().ok_or("No task card")?;
                    let inputs=card.inputs(env)?;
                    if inputs==card.initial || card.discard_confirm.as_ref()==Some(&inputs) {
                        match store.discard_draft(&card.slot) {
                            Ok(()) => self.pop_page(env,a,store)?,
                            Err(_) => set_text(env,card.error.as_obj(),"Не удалось сбросить черновик.")?,
                        }
                    } else if card.checkpoint(env,store,true)? {
                        card.discard_confirm=Some(inputs);
                        set_text(env,card.status.as_obj(),"Нажми «Сбросить» ещё раз, чтобы удалить правки.")?;
                    }
                }
                Action::Trash => {
                    let card=self.card.as_ref().ok_or("No task card")?;
                    if card.inputs(env)? != card.initial {
                        set_text(env,card.error.as_obj(),"Сначала сохрани или сбрось изменения.")?;
                    } else if let Some(id)=&card.id {
                        match store.trash_local(id) {
                            Ok(()) => {
                                self.show(env,a,store,Page::Trash)?;
                                self.history=Default::default();
                            }
                            Err(_) => set_text(env,card.error.as_obj(),"Не удалось переместить задачу в корзину.")?,
                        }
                    }
                }
                Action::Restore(id) => {
                    store.restore_local(id)?;
                    self.show(env,a,store,Page::Trash)?;
                }
                Action::ChooseChild(review,choice,inputs) => {
                    let card=self.card.as_ref().ok_or("No task card")?;
                    if card.inputs(env)? != *inputs {
                        set_text(env,card.error.as_obj(),"Сначала сохрани изменения и снова открой карточку.")?;
                    } else {
                        match store.resolve_child(review,*choice) {
                            Ok(())=>self.show(env,a,store,Page::Card(card.id.clone()))?,
                            Err(e)=>set_text(env,card.error.as_obj(),&e.to_string())?,
                        }
                    }
                }
                Action::RepeatOptions(panel) => {
                    let hidden = env.call_method(panel.as_obj(), "getVisibility", "()I", &[])?.i()? != 0;
                    visible(env, panel.as_obj(), hidden)?;
                }
                Action::Repeat(cadence, count, panel) => {
                    let card = self.card.as_mut().ok_or("No task card")?;
                    dawn::hide_keyboard(env, a)?;
                    let result = cadence.read(env, a, panel.as_obj())
                        .and_then(|rule| card.repeat(env, a, rule, count));
                    match result {
                        Ok(()) => {
                            visible(env, panel.as_obj(), false)?;
                            set_text(env, card.error.as_obj(), "")?;
                        }
                        Err(e) => set_text(env, card.error.as_obj(), &e.to_string())?,
                    }
                }
                Action::ReminderOptions => {
                    let card=self.card.as_ref().ok_or("No card")?;
                    let view=card.alert_options.as_obj();
                    let expand=env.call_method(view,"getVisibility","()I",&[])?.i()?!=0;
                    visible(env,view,expand)?;
                    if expand{dawn::hide_keyboard(env,a)?;}
                }
                Action::PickAlert(minutes) => {
                    let card=self.card.as_mut().ok_or("No card")?;
                    card.alert=*minutes;
                    visible(env,card.alert_options.as_obj(),false)?;
                    if minutes.is_some(){
                        card.checkpoint(env,store,true)?;
                        if super::alarms::settings(env,a,true).is_err(){let _=env.exception_clear();}
                    }
                    self.permission_label(env,a)?;
                }
                Action::AlertAccess=>{
                    if super::alarms::settings(env,a,false).is_err(){
                        let _=env.exception_clear();
                        if let Some(b)=&self.permission_button{button_text(env,b.as_obj(),"Открой настройки уведомлений Android")?;}
                    }
                }
                Action::CalendarEvent => {
                    let card=self.card.as_mut().ok_or("No task card")?;
                    set_text(env,card.error.as_obj(),"")?;
                    if let Err(err)=card.calendar_event(env,a,store) {
                        set_text(env,card.error.as_obj(),&err.to_string())?;
                    }
                }
                Action::AddBlock => {
                    let card=self.card.as_mut().ok_or("No task card")?;
                    if card.extra.len()>=15 {
                        set_text(env,card.error.as_obj(),"Доступно до 16 блоков.")?;
                    } else {
                        let base=if let Some(last)=card.extra.last() { &last.start } else { &card.start };
                        let initial=time::parse(&text(env,base)?).ok().flatten().map(|t|->Result<String>{
                            let next=time::day(t)?.end_utc();
                            Ok(format!("{} {}",&time::format(next)?[..10],time::clock(t)?))
                        }).transpose()?.unwrap_or_default();
                        card.extra(env,a,&initial,if initial.is_empty(){""}else{"30"},false)?;
                    }
                }
                Action::Save => {
                    let card = self.card.as_ref().ok_or("No task card")?;
                    match card
                        .read(env)
                        .and_then(|draft| store.commit_series_with_reminder(
                            draft, card.base.as_ref(), Some(&card.slot), card.planning(env)?,
                            &card.extra.iter().map(|row| row.separate).collect::<Vec<_>>(),
                            Some(planner_local_store::reminders::Edit{before:card.saved_alert,after:card.alert}),
                        ))
                    {
                        Ok(saved) => {
                            let force_inbox = card.id.is_none()
                                && card.parent_id.is_none()
                                && saved.block.is_none();
                            self.return_after_save(env, a, store, force_inbox)?;
                            if force_inbox {
                                if let Some(button) = self.archive_new.take() {
                                    visible(env,button.as_obj(),true)?;
                                    self.clicks.push(Click {button, action:Action::ArchiveNew(saved.task.id)});
                                }
                            }
                        }
                        Err(e) => set_text(env, card.error.as_obj(), &e.to_string())?,
                    }
                }
                Action::CreateSubtask(parent_id) => {
                    self.push_page(env, a, store, Page::NewSubtask(parent_id.clone()))?;
                }
                Action::Pick(field) => {
                    let card = self.card.as_ref().ok_or("No task card")?;
                    let target = match field {
                        picker::Field::Deadline => &card.deadline,
                        picker::Field::BlockStart => &card.start,
                    };
                    self.picker = Some(picker::Picker::show(env, a, *field, target.clone())?);
                }
                Action::Import(cmd)=>self.import_command(env,a,store,cmd.clone())?,
                Action::Vault(cmd)=>self.vault_cmd(env,a,store,*cmd)?,
                Action::ChooseLocal(kind)=>self.choose_local(env,a,store,*kind)?,
                Action::Transfer(action) => self.transfer_action(env, a, store, *action)?,
                Action::SaveSync => self.save_sync_settings(env, store)?,
                Action::StartSync => self.sync_now(env, store)?,
                Action::ResolveConflict(preview, choice) => {
                    self.apply_conflict(env, a, store, preview.as_ref().clone(), *choice)?
                }
                Action::InstallMod => match self.install_pending(env, store) {
                    Ok(()) => {
                        self.pending_mod = None;
                        self.mod_banner =
                            "Мод установлен. Разрешённые действия появятся в карточке задачи."
                                .into();
                        self.show(env, a, store, Page::Mods)?;
                    }
                    Err(e) => self.mod_notice(env, &e.to_string())?,
                },
                Action::UpdateMod(expected) => {
                    let outcome = match self.pending_mod.as_ref() {
                        Some(package) => store.update_local_mod_manifest(
                            package.manifest().id(), expected, package.manifest_bytes()
                        ),
                        None => Err("Нет пакета для обновления.".into()),
                    };
                    match outcome {
                        Ok(()) => {
                            self.pending_mod = None;
                            self.mod_banner = "Мод обновлён. Данные и разрешения сохранены.".into();
                            self.show(env, a, store, Page::Mods)?;
                        }
                        Err(e) => self.mod_notice(env, &e.to_string())?,
                    }
                }
                Action::PreviewModRollback(id, current, previous) => {
                    self.pending_mod = None;
                    self.mod_rollback = Some((id.clone(), current.clone(), previous.clone()));
                    self.show(env, a, store, Page::Mods)?;
                }
                Action::RollbackMod(id, current) => match store.rollback_local_mod(id, current) {
                    Ok(()) => {
                        self.mod_rollback = None;
                        self.mod_banner = "Предыдущая версия возвращена. Разрешения не восстановлены.".into();
                        self.show(env, a, store, Page::Mods)?;
                    }
                    Err(e) => self.mod_notice(env, &e.to_string())?,
                },
                Action::CancelMod => {
                    self.pending_mod = None;
                    self.mod_rollback = None;
                    self.mod_banner.clear();
                    self.show(env, a, store, Page::Mods)?;
                }
                Action::SetModEnabled(id, enabled) => {
                    store.set_local_mod_enabled(id, *enabled)?;
                    self.mod_banner = if *enabled {
                        "Мод включён."
                    } else {
                        "Мод отключён. Его данные сохранены."
                    }
                    .into();
                    self.show(env, a, store, Page::Mods)?;
                }
                Action::RevokeMod(id, permission) => {
                    store.revoke_local_mod_grant(id, *permission)?;
                    self.mod_banner = "Право отозвано. Сохранённые значения не удалены.".into();
                    self.show(env, a, store, Page::Mods)?;
                }
                Action::RunMod {
                    id,
                    action,
                    message,
                } => {
                    let task = self
                        .card
                        .as_ref()
                        .and_then(|card| card.id.as_ref())
                        .ok_or("Сначала сохрани задачу.")?;
                    match store.apply_local_mod_action(task, id, action) {
                        Ok(()) => set_text(env, message.as_obj(), "Мод сохранил своё поле.")?,
                        Err(_) => set_text(
                            env,
                            message.as_obj(),
                            "Мод больше не может выполнить это действие.",
                        )?,
                    }
                }
                Action::AddCheck => {
                    let card = self.card.as_mut().ok_or("No task card")?;
                    match Title::parse(&text(env, &card.check_input)?) {
                        Ok(title) => {
                            card.add_check(env, a, None, title.as_str().into(), false)?;
                            set_text(env, card.check_input.as_obj(), "")?;
                            set_text(env, card.error.as_obj(), "")?;
                        }
                        Err(why) => set_text(env, card.error.as_obj(), why)?,
                    }
                }
            }
            return Ok(());
        }
        Ok(())
    }
}

impl Card {
    fn inputs(&self, env:&mut JNIEnv<'_>)->Result<Vec<String>> {
        let mut values=vec![checked(env,&self.done)?.to_string()];
        for field in [&self.title,&self.note,&self.deadline,&self.start,&self.minutes,&self.check_input] {
            values.push(text(env,field)?);
        }
        for item in &self.items {
            values.push(item.title.clone());
            values.push(checked(env,&item.view)?.to_string());
        }
        values.push(text(env,&self.project)?);
        values.push(text(env,&self.tags)?);
        for extra in &self.extra {
            env.with_local_frame(12,|env|->Result<()>{
                values.push(text(env,&extra.start)?);
                values.push(text(env,&extra.minutes)?);
                Ok(())
            })?;
        }
        values.push("alert".into());
        values.push(self.alert.map(|m|m.to_string()).unwrap_or_default());
        Ok(values)
    }

    fn add_check(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        id: Option<String>,
        title: String,
        done: bool,
    ) -> Result<()> {
        let cb = new_view(env, a, "android/widget/CheckBox")?;
        set_text(env, &cb, &title)?;
        set_bool(env, &cb, "setChecked", done)?;
        add(env, self.check_rows.as_obj(), &cb)?;
        self.items.push(Check {
            view: env.new_global_ref(cb)?,
            id,
            title,
        });
        Ok(())
    }

    fn read(&self, env: &mut JNIEnv<'_>) -> Result<CardDraft> {
        let title = Title::parse(&text(env, &self.title)?)?;
        let deadline_utc = time::parse(&text(env, &self.deadline)?)?;
        let start = time::parse(&text(env, &self.start)?)?;
        let minutes = text(env, &self.minutes)?;
        let block = if let Some(s) = start {
            let mins = minutes
                .trim()
                .parse::<i64>()
                .ok()
                .filter(|n| (1..=1440).contains(n))
                .ok_or("Укажи длительность от 1 до 1440 минут.")?;
            Some(TimeSpan::new(s, s + mins * 60)?)
        } else if minutes.trim().is_empty() {
            None
        } else {
            return Err("Укажи начало блока или очисти длительность.".into());
        };
        let mut checklist = Vec::new();
        for item in &self.items {
            checklist.push(ChecklistDraft {
                id: item.id.clone(),
                title: Title::parse(&item.title)?,
                done: checked(env, &item.view)?,
            });
        }
        let pending = text(env, &self.check_input)?;
        if !pending.trim().is_empty() {
            checklist.push(ChecklistDraft {
                id: None,
                title: Title::parse(&pending)?,
                done: false,
            });
        }
        Ok(CardDraft {
            id: self.id.clone(),
            title,
            body_md: text(env, &self.note)?,
            done: checked(env, &self.done)?,
            deadline_utc,
            block,
            checklist,
            parent_id: self.parent_id.clone(),
        })
    }
}

impl Ui {
    pub(super) fn permission_label(&self, env:&mut JNIEnv,a:&JObject)->Result<()>{
        let Some(b)=&self.permission_button else{return Ok(())};
        if let Some(c)=&self.card{
            let caption=match c.alert{
                None=>"Напоминание · Выкл".to_string(),
                Some(0)=>"Напомнить в начале".to_string(),
                Some(60)=>"Напомнить за час".to_string(),
                Some(1440)=>"Напомнить за день".to_string(),
                Some(n)=>format!("Напомнить за {n} мин"),
            };
            button_text(env,c.alert_button.as_obj(),&caption)?;
            if c.alert.is_none(){return visible(env,b.as_obj(),false)}
        }
        let (message,attention)=super::alarms::status(env,a).unwrap_or_else(|_|{
            let _=env.exception_clear();
            ("Проверить уведомления Android",true)
        });
        button_text(env,b.as_obj(),message)?;
        visible(env,b.as_obj(),self.card.is_none()||attention)
    }
}
