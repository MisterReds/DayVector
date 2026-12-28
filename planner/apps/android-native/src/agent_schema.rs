//! Schemas guide the model. Rust deserialization, capabilities, the current
//! snapshot and the local review enforce the contract independently.
use serde_json::{json, Value};
fn function(name: &str, description: &str, props: Value, required: &[&str]) -> Value {
    json!({"type":"function","name":name,"description":description,"strict":false,
        "parameters":{"type":"object","properties":props,"required":required,"additionalProperties":false}})
}
pub(super) fn tools(tables: bool, transfer: bool) -> Vec<Value> {
    let date = json!({"type":"string","description":"YYYY-MM-DD HH:MM, local time"});
    let next = json!({"type":"boolean","description":"true, если для исходного поручения нужны дальнейшие шаги после подтверждения. Приложение предложит продолжить."});
    let mut tools=vec![
        function("read_planner","Поиск по задачам DayVector, расписанию, срокам и разрешённым заметкам. Если доступа нет, сам запрос покажет пользователю выбор доступа. agenda считает свободные интервалы по всему календарю и возвращает до 32 окон, deadlines — задачи со сроком. Для этих двух режимов обязательны from и until (конец не входит). Для остальных даты не указывай. Поле target задачи или её блока можно использовать в propose_plan. Когда важно само содержимое карточки, вызови details только с target из текущего поиска или сообщения. Он вернёт описание, проект, теги, чек-лист, родителя и названия подзадач.",json!({
            "view":{"enum":["open","done","unscheduled","overdue","deadlines","agenda","notes","details"],"type":"string"},
            "target":{"type":"integer","minimum":1,"description":"Только для details. Номер цели текущего сообщения."},
            "include_text":{"type":"boolean","description":"При непустом query дополнительно искать по описанию, чек-листу, тегам и проекту. Для задач. По умолчанию только название."},
            "from_import":{"type":"boolean","description":"Только задачи из последнего переноса в этом чате или, если его нет, последнего импорта на телефоне. Не для notes. В agenda свободное время всегда учитывает и прочие задачи."},
            "query":{"type":"string","description":"Необязательная подстрока названия или текста разрешённой заметки"},
            "from":date,"until":date,
            "offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":32}
        }),&["view"]),
        function("propose_plan","Показать на телефоне изменения, требующие подтверждения. Вызывай один раз со всеми пунктами. create требует title и может включать deadline и пару start + minutes. schedule назначает или переносит блок по target, start и minutes. deadline задаёт срок по target и deadline. complete завершает задачу по target. Не соединяй complete с другими изменениями той же задачи. Передавай только нужные поля. Используй свежие target из текущего сообщения или read_planner.",json!({
            "continue_after":next,
            "actions":{"type":"array","minItems":1,"maxItems":16,"items":{
                "type":"object","additionalProperties":false,"required":["op"],"properties":{
                    "op":{"type":"string","enum":["create","schedule","deadline","complete"]},
                    "target":{"type":"integer","minimum":1},"title":{"type":"string","maxLength":160},
                    "start":date,"minutes":{"type":"integer","minimum":1,"maximum":1440},"deadline":date
                }
            }}
        }),&["actions"])
    ];
    if tables {
        tools.push(function("read_tables","Чтение подключённой SQLite или JSON. До 4 запросов по каталогу за один шаг. Считай по всем строкам с помощью агрегатов.",json!({
            "queries":{"type":"array","minItems":1,"maxItems":4,"items":{
                "type":"object","additionalProperties":false,"required":["table","op"],"properties":{
                    "table":{"type":"integer","minimum":1},
                    "op":{"type":"string","enum":["rows","schema","count","sum","avg","min","max"]},
                    "columns":{"type":"array","items":{"type":"string"}},
                    "filters":{"type":"array","maxItems":8,"items":{"type":"object","additionalProperties":false,
                        "required":["column","op","value"],"properties":{
                            "column":{"type":"string"},"op":{"type":"string","enum":["eq","ne","lt","le","gt","ge","contains"]},
                            "value":{"type":["string","number","null"]}
                        }}},
                    "order":{"type":"string"},"desc":{"type":"boolean"},"group":{"type":"string"},
                    "offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":100}
                }
            }}
        }),&["queries"]));
    }
    if transfer {
        let mut args = if tables {
            let mut columns = json!({"table":{"type":"integer","minimum":1}});
            for name in [
                "title", "id", "body", "parent", "done", "deleted", "deadline", "start", "end",
                "minutes", "project", "tags",
            ] {
                columns[name] = json!({"type":"string"});
            }
            json!({"mapping":{"type":"object","additionalProperties":false,"required":["table","title"],"properties":columns}})
        } else {
            json!({})
        };
        args["compare_with_plan"] = json!({"type":"boolean","description":"При просьбе сверить с планом включи true. DayVector проверит совпадения всех распознанных задач с видимыми делами по названию и описанию. Нужен доступ к плану."});
        tools.push(function("inspect_import","Подсчитать задачи и связи во всём файле без записи. Для сверки передай compare_with_plan=true. Сначала используй автоматический выбор полей. Если автоопределение не удалось, изучи схему, затем укажи в mapping номер таблицы и точные имена доступных полей. id и parent для связей, body для описания, project для названия проекта. Не выдумывай отсутствующие поля.",args,&[]));
        tools.push(function("prepare_import","Открыть сверку и подтверждение массового переноса задач из текущего файла в DayVector. Вызывай при просьбе перенести все задачи, включая подзадачи, из базы, резервной копии или выгрузки. Не для отдельного проекта или смены даты.",json!({"continue_after":next}),&[]));
    }
    tools
}

pub(super) const IMPORT:&str="Массовый перенос доступен через prepare_import прямо в этом чате. При прямой просьбе о переносе всех задач сразу вызови prepare_import без построчного анализа. Если не удалось определить таблицу, выясни схему, сопоставь поля через inspect_import с mapping, проверь счётчики и вызови prepare_import без параметров. Он использует последнюю успешно проверенную схему. Не заменяй импорт вызовами create. Если спрашивают о содержимом или возможности переноса, сначала вызови inspect_import. Для сравнения всех задач с планом вызови inspect_import с compare_with_plan=true. Число несовпадений с видимыми задачами не гарантирует число новых при импорте. Переносятся распознанные задачи, описание, состояние, родительские связи, сроки, блоки, проекты и теги. Поддержка полей зависит от схемы. Не обещай перенести все таблицы, историю, удалённое, файлы, напоминания, учётные данные или настройки. Если нужна полная копия всех этих данных, объясни ограничение и уточни, согласен ли пользователь на перенос задач.";
