//! Quality gates for push-messenger.

pub mod arguments;
pub mod attribute_rules;
pub mod banned_words;
pub mod baseline;
pub mod baseline_command;
pub mod code_lines;
pub mod complexity;
pub mod document_review;
pub mod documents;
pub mod duplicate_tokens;
pub mod duplicates;
pub mod function_items;
pub mod functions;
pub mod git;
pub mod growth;
pub mod limits;
pub mod macro_scan;
pub mod measure;
pub mod other_files;
pub mod prose_block;
pub mod renames;
pub mod sentences;
pub mod silenced;
pub mod silenced_config;
pub mod silenced_rule;
pub mod sources;
pub mod static_checks;
pub mod test_attributes;
pub mod test_modules;
pub mod test_regions;

#[cfg(test)]
mod test_repository;
