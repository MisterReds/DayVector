use std::{fs, io, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    Today,
    Inbox,
}

impl Start {
    pub fn load(dir: &Path) -> Self {
        match fs::read(dir.join("start-page")).as_deref() {
            Ok(b"inbox") => Self::Inbox,
            _ => Self::Today,
        }
    }

    pub fn save(self, dir: &Path) -> io::Result<()> {
        let tmp = dir.join("start-page.tmp");
        let value = match self {
            Self::Today => "today",
            Self::Inbox => "inbox",
        };
        fs::write(&tmp, value)?;
        fs::rename(tmp, dir.join("start-page"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choice_survives_reopen_and_failed_write() {
        let dir = std::env::temp_dir().join(format!("dv-start-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        assert_eq!(Start::load(&dir), Start::Today);
        Start::Inbox.save(&dir).unwrap();
        assert_eq!(Start::load(&dir), Start::Inbox);
        fs::create_dir(dir.join("start-page.tmp")).unwrap();
        assert!(Start::Today.save(&dir).is_err());
        assert_eq!(Start::load(&dir), Start::Inbox);
        fs::remove_dir(dir.join("start-page.tmp")).unwrap();
        Start::Today.save(&dir).unwrap();
        assert_eq!(Start::load(&dir), Start::Today);
        fs::remove_dir_all(dir).unwrap();
    }
}
