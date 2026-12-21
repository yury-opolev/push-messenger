//! The thin interface to a table service: tables, entities, queries and entity-group
//! transactions. [`super::AzureTables`] speaks to Azure and Azurite. A filter is built from
//! typed clauses, so a value from outside can never change its shape.

use async_trait::async_trait;
use serde_json::{Map, Value};

/// The most operations one transaction holds.
pub const MAX_OPERATIONS: usize = 100;

/// The `If-Match` value that matches any version.
pub const ANY: &str = "*";

/// Why a table service did not do what was asked.
#[derive(Debug, thiserror::Error)]
pub enum TableError {
    #[error("the table service cannot be reached: {0}")]
    Request(String),
    #[error("the table service answered HTTP {status}: {code}")]
    Status { status: u16, code: String },
    #[error("the table service's answer is not valid: {0}")]
    Malformed(String),
    #[error("a table request is not allowed: {0}")]
    Refused(&'static str),
}

/// A row: its keys, its version and its properties. Numbers and texts are all the types the
/// hot store uses, so an entity reads the same with or without type annotations.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entity {
    pub partition: String,
    pub row: String,
    /// The version the service gave. Empty for an entity that was not read.
    pub etag: Option<String>,
    pub properties: Map<String, Value>,
}

impl Entity {
    pub fn new(partition: impl Into<String>, row: impl Into<String>) -> Entity {
        Entity {
            partition: partition.into(),
            row: row.into(),
            ..Entity::default()
        }
    }

    pub fn with(mut self, name: &str, value: impl Into<Value>) -> Entity {
        self.properties.insert(name.to_string(), value.into());
        self
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        self.properties.get(name)?.as_str()
    }

    /// A number property, whether the service sent it as a number or as a text.
    pub fn number(&self, name: &str) -> Option<i64> {
        match self.properties.get(name)? {
            Value::Number(number) => number.as_i64(),
            Value::String(text) => text.parse().ok(),
            _ => None,
        }
    }

    /// About how many bytes the entity takes on the wire.
    pub fn size(&self) -> usize {
        let properties: usize = self
            .properties
            .iter()
            .map(|(name, value)| name.len() + value.to_string().len() + 8)
            .sum();
        self.partition.len() + self.row.len() + properties + 128
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Clause {
    PartitionEq(String),
    PartitionRange(String, String),
    RowRange(String, String),
    PropertyEq(&'static str, String),
}

/// Which entities a query reads. Clauses all hold at once. Ranges include the first bound and
/// exclude the second.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    clauses: Vec<Clause>,
    select: Option<&'static [&'static str]>,
}

pub(super) fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

impl Filter {
    pub fn new() -> Filter {
        Filter::default()
    }

    pub fn partition_eq(mut self, partition: &str) -> Filter {
        self.clauses.push(Clause::PartitionEq(partition.into()));
        self
    }

    pub fn partition_range(mut self, from: &str, to: &str) -> Filter {
        self.clauses
            .push(Clause::PartitionRange(from.into(), to.into()));
        self
    }

    pub fn row_range(mut self, from: &str, to: &str) -> Filter {
        self.clauses.push(Clause::RowRange(from.into(), to.into()));
        self
    }

    pub fn property_eq(mut self, name: &'static str, value: &str) -> Filter {
        self.clauses.push(Clause::PropertyEq(name, value.into()));
        self
    }

    /// Returns only these properties, besides the keys.
    pub fn select(mut self, names: &'static [&'static str]) -> Filter {
        self.select = Some(names);
        self
    }

    /// The `$filter` of the query, empty for a filter that holds for every entity.
    pub fn render(&self) -> String {
        let parts: Vec<String> = self
            .clauses
            .iter()
            .map(|clause| match clause {
                Clause::PartitionEq(key) => format!("PartitionKey eq {}", quoted(key)),
                Clause::PartitionRange(from, to) => format!(
                    "PartitionKey ge {} and PartitionKey lt {}",
                    quoted(from),
                    quoted(to)
                ),
                Clause::RowRange(from, to) => {
                    format!("RowKey ge {} and RowKey lt {}", quoted(from), quoted(to))
                }
                Clause::PropertyEq(name, value) => format!("{name} eq {}", quoted(value)),
            })
            .collect();
        parts.join(" and ")
    }

    /// The `$select` of the query.
    pub fn render_select(&self) -> Option<String> {
        let names = self.select?;
        Some(format!("PartitionKey,RowKey,{}", names.join(",")))
    }

    #[cfg(test)]
    pub(super) fn clauses(&self) -> &[Clause] {
        &self.clauses
    }

    #[cfg(test)]
    pub(super) fn selected(&self) -> Option<&'static [&'static str]> {
        self.select
    }
}

/// One step of a transaction.
#[derive(Clone, Debug, PartialEq)]
pub enum Operation {
    /// Adds an entity, and conflicts when it exists.
    Insert(Entity),
    InsertOrReplace(Entity),
    /// Sets the properties given, and keeps the others. `if_match` is a version or [`ANY`].
    Merge {
        entity: Entity,
        if_match: String,
    },
    Delete {
        row: String,
        if_match: String,
    },
}

impl Operation {
    pub fn merge(entity: Entity, if_match: &str) -> Operation {
        Operation::Merge {
            entity,
            if_match: if_match.into(),
        }
    }

    pub fn delete(row: &str, if_match: &str) -> Operation {
        Operation::Delete {
            row: row.into(),
            if_match: if_match.into(),
        }
    }

    fn partition(&self) -> Option<&str> {
        match self {
            Operation::Insert(entity) | Operation::InsertOrReplace(entity) => {
                Some(&entity.partition)
            }
            Operation::Merge { entity, .. } => Some(&entity.partition),
            Operation::Delete { .. } => None,
        }
    }
}

/// Refuses a transaction the service would refuse: too many steps, or another partition.
pub fn validate(partition: &str, operations: &[Operation]) -> Result<(), TableError> {
    if operations.len() > MAX_OPERATIONS {
        return Err(TableError::Refused("a transaction holds at most 100 steps"));
    }
    let strangers = operations
        .iter()
        .filter_map(Operation::partition)
        .any(|other| other != partition);
    match strangers {
        true => Err(TableError::Refused("a transaction stays in one partition")),
        false => Ok(()),
    }
}

/// How a transaction ended. A refused step undoes all of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every step was done. The new version of each entity, in order: none for a delete.
    Done(Vec<Option<String>>),
    /// An insert met an entity that exists.
    Conflict,
    /// A step's version did not match.
    PreconditionFailed,
    /// An entity or the table is not there.
    Missing,
}

#[async_trait]
pub trait TableStore: Send + Sync {
    /// Creates a table. One that exists already is left as it is.
    async fn create_table(&self, name: &str) -> Result<(), TableError>;

    /// Deletes a table. One that is not there counts as deleted.
    async fn delete_table(&self, name: &str) -> Result<(), TableError>;

    /// The tables whose names start with `prefix`.
    async fn list_tables(&self, prefix: &str) -> Result<Vec<String>, TableError>;

    /// The entities that `filter` selects, in key order. A table that is not there is empty.
    async fn query(&self, table: &str, filter: &Filter) -> Result<Vec<Entity>, TableError>;

    async fn get(
        &self,
        table: &str,
        partition: &str,
        row: &str,
    ) -> Result<Option<Entity>, TableError>;

    /// Runs the operations on one partition as one step.
    async fn transact(
        &self,
        table: &str,
        partition: &str,
        operations: &[Operation],
    ) -> Result<Outcome, TableError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filter_quotes_every_value_and_doubles_the_quote() {
        let filter = Filter::new()
            .partition_eq("a'b")
            .row_range("0'", "1")
            .property_eq("Actor", "x' or PartitionKey ne '");

        assert_eq!(
            filter.render(),
            "PartitionKey eq 'a''b' and RowKey ge '0''' and RowKey lt '1' and \
             Actor eq 'x'' or PartitionKey ne '''"
        );
        assert_eq!(Filter::new().render(), "");
    }

    #[test]
    fn a_range_and_a_selection_render_for_the_wire() {
        let filter = Filter::new()
            .partition_range("a", "b")
            .select(&["Kind", "Size"]);

        assert_eq!(
            filter.render(),
            "PartitionKey ge 'a' and PartitionKey lt 'b'"
        );
        assert_eq!(
            filter.render_select().as_deref(),
            Some("PartitionKey,RowKey,Kind,Size")
        );
        assert_eq!(Filter::new().render_select(), None);
    }

    #[test]
    fn an_entity_reads_numbers_sent_as_text_and_as_numbers() {
        let entity = Entity::new("p", "r")
            .with("Count", 7)
            .with("Big", "9007199254740993")
            .with("Name", "x");

        assert_eq!(entity.number("Count"), Some(7));
        assert_eq!(entity.number("Big"), Some(9_007_199_254_740_993));
        assert_eq!(entity.number("Name"), None);
        assert_eq!(entity.text("Name"), Some("x"));
        assert!(entity.size() > 128);
    }

    #[test]
    fn a_transaction_with_too_many_steps_or_two_partitions_is_refused() {
        let insert = |partition: &str, row: usize| {
            Operation::Insert(Entity::new(partition, row.to_string()))
        };
        let many: Vec<Operation> = (0..=MAX_OPERATIONS).map(|row| insert("p", row)).collect();

        assert!(validate("p", &many[..MAX_OPERATIONS]).is_ok());
        assert!(matches!(validate("p", &many), Err(TableError::Refused(_))));
        let mixed = [insert("p", 1), Operation::merge(Entity::new("q", "1"), ANY)];
        assert!(matches!(validate("p", &mixed), Err(TableError::Refused(_))));
        assert!(validate("p", &[Operation::delete("1", ANY)]).is_ok());
    }
}
