#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub id: String,
    pub parent_id: Option<String>,
    pub title: String,
    pub body_md: String,
    pub done: bool,
}

/// An actual interval, independent of the task's deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeSpan {
    start_utc: i64,
    end_utc: i64,
}

impl TimeSpan {
    /// The interval uses Unix seconds and includes its start, not its end.
    pub fn new(start_utc: i64, end_utc: i64) -> Result<Self, &'static str> {
        if end_utc <= start_utc {
            return Err("Окончание должно быть позже начала.");
        }
        Ok(Self { start_utc, end_utc })
    }

    pub fn start_utc(self) -> i64 {
        self.start_utc
    }

    pub fn end_utc(self) -> i64 {
        self.end_utc
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeBlock {
    pub id: String,
    pub task_id: String,
    pub span: TimeSpan,
}

#[derive(Debug)]
pub struct Title(String);

impl Title {
    pub fn parse(text: &str) -> Result<Self, &'static str> {
        let text = text.trim();
        if text.is_empty() {
            return Err("Введите название задачи.");
        }
        if text.contains(['\n', '\r', '\0']) {
            return Err("Введите название одной строкой.");
        }
        Ok(Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub enum Command {
    Add(Title),
    Edit {
        id: String,
        title: Title,
        body_md: String,
    },
    SetDone {
        id: String,
        done: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_edges_and_preserves_russian_text() {
        let title = Title::parse("  Подготовить смету № 2 📝  ").unwrap();
        assert_eq!(title.as_str(), "Подготовить смету № 2 📝");
    }

    #[test]
    fn rejects_blank_or_multiline_titles() {
        for invalid in ["", " \t\u{2003}", "две\nстроки", "а\rб", "а\0б"] {
            assert!(Title::parse(invalid).is_err());
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecklistItem {
    pub id: String,
    pub title: String,
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskPlan {
    pub task: Task,
    pub deadline_utc: Option<i64>,
    pub block: Option<TimeBlock>,
    pub checklist: Vec<ChecklistItem>,
}

/// The UI saves a complete card with one transaction. Item IDs are optional
/// only for new rows; existing IDs must belong to the edited task.
pub struct ChecklistDraft {
    pub id: Option<String>,
    pub title: Title,
    pub done: bool,
}

pub struct CardDraft {
    pub id: Option<String>,
    pub title: Title,
    pub body_md: String,
    pub done: bool,
    pub deadline_utc: Option<i64>,
    pub block: Option<TimeSpan>,
    pub checklist: Vec<ChecklistDraft>,
    pub parent_id: Option<String>,
}

/// Local snapshot. The assistant only receives a per-request reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanTarget {
    pub task_id: String,
    pub deadline_utc: Option<i64>,
    pub title: String,
    pub blocks: std::sync::Arc<[TimeBlock]>,
    /// None is valid only for a task without blocks.
    pub block_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanChange {
    Create {
        title: String,
        span: Option<TimeSpan>,
        deadline_utc: Option<i64>,
    },
    Schedule {
        target: PlanTarget,
        span: TimeSpan,
    },
    Deadline {
        target: PlanTarget,
        at: i64,
    },
    Complete {
        target: PlanTarget,
    },
}
impl PlanChange {
    pub fn span(&self) -> Option<TimeSpan> {
        match self {
            Self::Create { span, .. } => *span,
            Self::Schedule { span, .. } => Some(*span),
            Self::Deadline { .. } | Self::Complete { .. } => None,
        }
    }
}
