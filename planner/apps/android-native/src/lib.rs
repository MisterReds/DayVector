#[cfg(target_os = "android")]
mod android;

#[cfg(any(target_os = "android", test))]
mod timeline;
#[cfg(any(target_os = "android", test))]
mod navigation;
#[cfg(any(target_os = "android", test))]
mod filters;

#[cfg(any(target_os = "android", test))]
mod note_links;

#[cfg(any(target_os = "android", test))]
mod startup;

#[cfg(any(target_os = "android", test))]
mod chat;

#[cfg(any(target_os = "android", test))]
mod agent;

#[cfg(any(target_os = "android", test))]
mod markup;

#[cfg(target_os = "android")]
use android::time;
#[cfg(all(not(target_os="android"),test))]
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
#[cfg(all(not(target_os="android"),test))]
#[allow(dead_code)]
mod time;

#[cfg(any(target_os = "android", test))]
mod conversation;
#[cfg(any(target_os = "android", test))]
mod context_picker;

#[cfg(any(target_os = "android", test))]
mod proposal;
#[cfg(any(target_os = "android", test))]
mod plan_memory;
#[cfg(any(target_os = "android", test))]
mod document;
#[cfg(any(target_os = "android", test))]
mod clip;
#[cfg(any(target_os = "android", all(target_os="linux", test)))]
mod file_source;

#[cfg(any(target_os = "android", test))]
mod voice;

#[cfg(any(target_os = "android", test))]
mod giga;
#[cfg(any(target_os = "android", test))]
mod giga_install;
#[cfg(any(target_os = "android", test))]
mod early;
#[cfg(any(target_os = "android", test))]
mod dictation;
#[cfg(any(target_os = "android", test))]
mod model_list;

#[cfg(any(target_os = "android", test))]
mod chat_zip;
#[cfg(any(target_os = "android", test))]
mod database_agent;
#[cfg(any(target_os = "android", test))]
mod full_analysis;
#[cfg(any(target_os = "android", test))]
mod assignments;

#[cfg(any(target_os = "android", test))]
mod reply;

#[cfg(any(target_os = "android", test))]
mod photo;
