//! A selected document belongs to its initiating screen. Never infer the
//! operation (in particular a restore) from an untrusted MIME or filename.
use super::super::{chat_file, mod_file, portable_file, Result};
use super::Ui;
use jni::{objects::JObject, JNIEnv};
use planner_local_store::Store;

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Package,
    Data(portable_file::Format),
}
impl Ui {
    pub fn close_mod(&self, env: &mut JNIEnv) {
        if let Some(r) = self.mod_read.as_ref() {
            r.cancel(env);
        }
    }

    fn open_failed(&mut self, kind: Kind) {
        let why = "Нет доступа к файлу. Выбери локальную копию в «Загрузках».";
        match kind {
            Kind::Package => self.imported(Err(why)),
            Kind::Data(_) => self.receive_transfer(Err(why.into())),
        }
    }
    pub(super) fn choose_local(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        store: &Store,
        kind: Kind,
    ) -> Result<()> {
        if self.local_pick.is_some() {
            return Ok(());
        }
        match chat_file::pick(env, a) {
            Ok(ticket) => self.local_pick = Some((kind, ticket)),
            Err(_) => {
                let _ = env.exception_clear();
                self.open_failed(kind);
                self.show(env, a, store, self.page.clone())?;
            }
        }
        Ok(())
    }
    pub(super) fn poll_local_file(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        store: &Store,
    ) -> Result<()> {
        if let Some((kind, choice)) = self
            .local_pick
            .as_ref()
            .and_then(|(kind, ticket)| ticket.take_uri().map(|c| (*kind, c)))
        {
            self.local_pick = None;
            let loaded = match choice {
                chat_file::Outcome::Cancelled => return Ok(()),
                chat_file::Outcome::Unreadable => Err("No document grant".into()),
                chat_file::Outcome::Selected(uri) => match kind {
                    Kind::Package => mod_file::Import::from_uri(env, a, uri.as_obj())
                        .map(|file| self.import_start(file)),
                    Kind::Data(format) => {
                        portable_file::Import::from_uri(env, a, uri.as_obj(), format)
                            .map(|file| self.receive_transfer(Ok(file)))
                    }
                },
            };
            if loaded.is_err() {
                let _ = env.exception_clear();
                self.open_failed(kind);
            }
            self.show(env, a, store, self.page.clone())?;
        }
        if let Some(result) = self.mod_read.as_ref().and_then(|r| r.poll(env)) {
            self.mod_read = None;
            self.imported(result);
            self.show(env, a, store, self.page.clone())?;
        }
        Ok(())
    }
}
