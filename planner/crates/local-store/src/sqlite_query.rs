//! Structured queries only. A Table is obtained exclusively from the chosen snapshot.
use super::{budget, cell, quote, Table};
use rusqlite::{functions::FunctionFlags, params_from_iter, types::Value as Sql};
use serde::Deserialize;
use serde_json::{json, Value};
const INVALID: &str = "Недопустимый запрос или недоступное поле.";
const FAILED: &str = "Запрос не выполнен. Уточни фильтр или выбери меньше полей.";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub table: usize,
    op: String,
    #[serde(default)]
    columns: Vec<String>,
    #[serde(default)]
    filters: Vec<Filter>,
    group: Option<String>,
    order: Option<String>,
    #[serde(default)]
    desc: bool,
    #[serde(default)]
    offset: u32,
    limit: Option<u32>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    column: String,
    op: String,
    value: Value,
}
type R<T> = Result<T, &'static str>;
impl Table {
    fn column(&self, name: &str) -> R<String> {
        if self.columns.iter().any(|c| c == name) {
            Ok(quote(name))
        } else {
            Err(INVALID)
        }
    }
    pub fn read(&self, q: &Query) -> R<Value> {
        let limit = q.limit.unwrap_or(30).clamp(1, 100) as usize;
        if q.op == "schema" {
            let cols = self
                .columns
                .iter()
                .skip(q.offset as usize)
                .take(limit)
                .collect::<Vec<_>>();
            return Ok(
                json!({"columns":cols,"total":self.columns.len(),"offset":q.offset,"excluded_fields":self.partial}),
            );
        }
        if q.filters.len() > 8 || q.columns.len() > 32 {
            return Err(INVALID);
        }
        let mut labels = vec![];
        let mut select = vec![];
        let group = q.group.as_deref().map(|s| self.column(s)).transpose()?;
        if let Some(g) = &group {
            labels.push(q.group.clone().unwrap());
            select.push(format!("CASE WHEN typeof({g})!='blob' THEN {g} END"));
        }
        let mut default_subset = false;
        match q.op.as_str() {
            "rows" if group.is_none() => {
                labels = if q.columns.is_empty() {
                    default_subset = self.columns.len() > 12;
                    self.columns.iter().take(12).cloned().collect()
                } else {
                    q.columns.clone()
                };
                for col in &labels {
                    select.push(self.column(col)?);
                }
            }
            "count" if q.columns.is_empty() => {
                select.push("count(*)".into());
                labels.push("count".into());
            }
            "sum" | "avg" | "min" | "max" if q.columns.len() == 1 => {
                let col = self.column(&q.columns[0])?;
                let condition = if matches!(q.op.as_str(), "sum" | "avg") {
                    "IN ('integer','real')"
                } else {
                    "!='blob'"
                };
                select.push(format!(
                    "{}(CASE WHEN typeof({col}) {condition} THEN {col} END)",
                    q.op
                ));
                labels.push(format!("{}({})", q.op, q.columns[0]));
            }
            _ => return Err(INVALID),
        }
        let mut sql = format!(
            "SELECT {} FROM main.{}",
            select.join(","),
            quote(&self.name)
        );
        let mut params = vec![];
        let mut predicates = vec![];
        for filter in &q.filters {
            let col = self.column(&filter.column)?;
            let val = match &filter.value {
                Value::String(s) if s.len() <= 1024 => Sql::Text(s.clone()),
                Value::Number(n) if n.is_i64() => Sql::Integer(n.as_i64().ok_or(INVALID)?),
                Value::Number(n) if n.is_f64() => Sql::Real(n.as_f64().ok_or(INVALID)?),
                Value::Bool(b) => Sql::Integer(i64::from(*b)),
                Value::Null => Sql::Null,
                _ => return Err(INVALID),
            };
            let op = match filter.op.as_str() {
                "eq" => "IS",
                "ne" => "IS NOT",
                "lt" => "<",
                "le" => "<=",
                "gt" => ">",
                "ge" => ">=",
                "contains" => {
                    let Sql::Text(s) = val else {
                        return Err(INVALID);
                    };
                    if s.is_empty() {
                        return Err(INVALID);
                    }
                    params.push(Sql::Text(s.to_lowercase()));
                    predicates.push(format!("dv_contains({col},?)"));
                    continue;
                }
                _ => return Err(INVALID),
            };
            params.push(val);
            predicates.push(format!("({col} {op} ? AND typeof({col})!='blob')"));
        }
        if !predicates.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&predicates.join(" AND "));
        }
        if group.is_some() {
            sql.push_str(" GROUP BY 1");
        }
        if let Some(order) = &q.order {
            let key = if q.op == "rows" {
                self.column(order)?
            } else if order == "result" {
                select.len().to_string()
            } else if q.group.as_ref() == Some(order) {
                "1".into()
            } else {
                return Err(INVALID);
            };
            sql.push_str(&format!(
                " ORDER BY {key} {}",
                if q.desc { "DESC" } else { "ASC" }
            ));
        }
        sql.push_str(&format!(" LIMIT {} OFFSET {}", limit + 1, q.offset));
        let db = self.db.lock().map_err(|_| FAILED)?;
        budget(&db, 12);
        let mut stmt = db.prepare(&sql).map_err(|_| FAILED)?;
        if !stmt.readonly() {
            return Err(INVALID);
        }
        let mut rows = stmt.query(params_from_iter(params)).map_err(|_| FAILED)?;
        let mut data = vec![];
        let mut more = false;
        let mut clipped = false;
        let mut size = 0;
        while let Some(row) = rows.next().map_err(|_| FAILED)? {
            if data.len() == limit {
                more = true;
                break;
            }
            let mut values = vec![];
            for i in 0..labels.len() {
                values.push(cell(
                    row.get_ref(i).map_err(|_| FAILED)?,
                    2048,
                    &mut clipped,
                ));
            }
            let line = Value::Array(values);
            size += line.to_string().len() + 1;
            if size > 24 * 1024 {
                if data.is_empty() {
                    return Err("Строка слишком длинная. Выбери меньше столбцов.");
                }
                more = true;
                break;
            }
            data.push(line);
        }
        Ok(
            json!({"columns":labels,"rows":data,"offset":q.offset,"more":more,"clipped":clipped,"subset":default_subset,"excluded_fields":self.partial}),
        )
    }
}
pub(super) fn register(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    db.create_scalar_function(
        "dv_contains",
        2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DIRECTONLY,
        |ctx| {
            let needle = ctx.get_raw(1).as_str()?;
            Ok(ctx
                .get_raw(0)
                .as_str()
                .is_ok_and(|text| text.to_lowercase().contains(needle)))
        },
    )
}
