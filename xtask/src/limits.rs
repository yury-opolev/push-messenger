//! Every limit of the quality gates, in one place.

/// What is measured. The order is the order of `DEFINITIONS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Measure {
    Cyclomatic,
    Cognitive,
    FunctionLines,
    Statements,
    Parameters,
    Depth,
    Closures,
    FileLines,
    Duplicates,
    DocSentence,
    DocAverage,
    DocWord,
    Silenced,
    Coverage,
}

/// Product code and test code have different limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    Product,
    Test,
}

/// Share of changed lines that tests must cover, in whole percents.
pub const CHANGED_LINES_PERCENT: u32 = 90;

struct Definition {
    name: &'static str,
    product: Option<u32>,
    test: Option<u32>,
}

const fn define(name: &'static str, product: Option<u32>, test: Option<u32>) -> Definition {
    Definition {
        name,
        product,
        test,
    }
}

const DEFINITIONS: [Definition; 14] = [
    define("cyclomatic", Some(10), Some(10)),
    define("cognitive", Some(10), Some(10)),
    define("function-lines", Some(60), None),
    define("statements", Some(40), None),
    define("parameters", Some(5), Some(5)),
    define("depth", Some(3), Some(3)),
    define("closures", Some(3), Some(5)),
    define("file-lines", Some(500), Some(1000)),
    define("duplicates", Some(3), None),
    define("doc-sentence", Some(30), None),
    define("doc-average", Some(18), None),
    define("doc-word", Some(0), None),
    define("silenced", Some(0), Some(0)),
    define("coverage", Some(90), None),
];

impl Measure {
    pub const ALL: [Measure; 14] = [
        Measure::Cyclomatic,
        Measure::Cognitive,
        Measure::FunctionLines,
        Measure::Statements,
        Measure::Parameters,
        Measure::Depth,
        Measure::Closures,
        Measure::FileLines,
        Measure::Duplicates,
        Measure::DocSentence,
        Measure::DocAverage,
        Measure::DocWord,
        Measure::Silenced,
        Measure::Coverage,
    ];

    /// The name used in the list of old problems and in messages.
    pub fn name(self) -> &'static str {
        DEFINITIONS[self as usize].name
    }

    /// The largest allowed value, or `None` when the measure does not apply to the scope.
    pub fn limit(self, scope: Scope) -> Option<u32> {
        let definition = &DEFINITIONS[self as usize];
        match scope {
            Scope::Product => definition.product,
            Scope::Test => definition.test,
        }
    }
}

/// One value over its limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub measure: Measure,
    /// The key in the list of old problems.
    pub key: String,
    /// `path:line`, for messages only.
    pub place: String,
    pub value: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table of the plan, written out: name, product limit, test limit.
    const AGREED: [(Measure, &str, Option<u32>, Option<u32>); 14] = [
        (Measure::Cyclomatic, "cyclomatic", Some(10), Some(10)),
        (Measure::Cognitive, "cognitive", Some(10), Some(10)),
        (Measure::FunctionLines, "function-lines", Some(60), None),
        (Measure::Statements, "statements", Some(40), None),
        (Measure::Parameters, "parameters", Some(5), Some(5)),
        (Measure::Depth, "depth", Some(3), Some(3)),
        (Measure::Closures, "closures", Some(3), Some(5)),
        (Measure::FileLines, "file-lines", Some(500), Some(1000)),
        (Measure::Duplicates, "duplicates", Some(3), None),
        (Measure::DocSentence, "doc-sentence", Some(30), None),
        (Measure::DocAverage, "doc-average", Some(18), None),
        (Measure::DocWord, "doc-word", Some(0), None),
        (Measure::Silenced, "silenced", Some(0), Some(0)),
        (Measure::Coverage, "coverage", Some(90), None),
    ];

    #[test]
    fn has_the_agreed_values() {
        for (measure, name, product, test) in AGREED {
            assert_eq!(measure.name(), name);
            assert_eq!(
                measure.limit(Scope::Product),
                product,
                "{name} in product code"
            );
            assert_eq!(measure.limit(Scope::Test), test, "{name} in test code");
        }
    }

    #[test]
    fn lists_every_measure_once_in_the_agreed_order() {
        let agreed: Vec<Measure> = AGREED.iter().map(|row| row.0).collect();
        assert_eq!(Measure::ALL.to_vec(), agreed);
    }

    #[test]
    fn asks_for_changed_lines_to_be_covered_to_ninety_percent() {
        assert_eq!(CHANGED_LINES_PERCENT, 90);
    }
}
