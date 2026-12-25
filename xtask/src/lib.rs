//! Quality gates for push-messenger.

pub mod arguments;
pub mod attribute_rules;
pub mod banned_words;
pub mod baseline;
pub mod baseline_command;
pub mod check;
pub mod check_command;
pub mod check_run;
pub mod code_lines;
pub mod complexity;
pub mod coverage;
pub mod coverage_command;
pub mod coverage_floors;
pub mod covered_lines;
pub mod diff_lines;
pub mod document_review;
pub mod documents;
pub mod duplicate_tokens;
pub mod duplicates;
pub mod file_coverage;
pub mod function_bodies;
pub mod function_items;
pub mod functions;
pub mod git;
pub mod growth;
pub mod hook;
pub mod lcov;
pub mod limits;
pub mod macro_scan;
pub mod measure;
pub mod other_files;
pub mod problem_text;
pub mod prose_block;
pub mod quality_page;
pub mod renames;
pub mod scope_keys;
pub mod sentences;
pub mod silenced;
pub mod silenced_config;
pub mod silenced_rule;
pub mod sources;
pub mod static_checks;
pub mod step_process;
pub mod test_attributes;
pub mod test_modules;
pub mod test_regions;
pub mod unseen_files;
pub mod versions;
pub mod workspace_lints;

#[cfg(test)]
mod test_repository;

#[cfg(test)]
mod test_coverage;
