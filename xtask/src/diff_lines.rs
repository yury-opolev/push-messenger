//! The lines that a change added or changed, read from `git diff --unified=0`.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};

/// New path to the numbers of the lines that are new or changed, from the text of
/// `git diff --unified=0 -M` made with the prefixes `a/` and `b/`. A deleted file and a pure
/// rename have none. A path that git quotes is an error: it cannot be matched safely.
pub fn read_changed_lines(diff: &str) -> Result<BTreeMap<String, Vec<usize>>> {
    let mut reader = DiffReader {
        changes: BTreeMap::new(),
        path: None,
        unread: 0,
    };
    for (index, line) in diff.lines().enumerate() {
        reader
            .read_line(line)
            .with_context(|| format!("diff line {}", index + 1))?;
    }
    Ok(reader.changes)
}

struct DiffReader {
    changes: BTreeMap<String, Vec<usize>>,
    /// The new path of the file being read; `None` for a deleted file.
    path: Option<String>,
    /// Lines of the current hunk that are still to come. Their text is not read, because an
    /// added line may look like a header.
    unread: usize,
}

impl DiffReader {
    fn read_line(&mut self, line: &str) -> Result<()> {
        if self.unread > 0 {
            if !line.starts_with('\\') {
                self.unread -= 1;
            }
        } else if line.starts_with("diff --git ") {
            self.path = None;
        } else if let Some(name) = line.strip_prefix("+++ ") {
            self.path = read_new_path(name)?;
        } else if let Some(header) = line.strip_prefix("@@ ") {
            self.read_hunk(header)?;
        }
        Ok(())
    }

    /// `-<start>[,<count>] +<start>[,<count>] @@ ...`
    fn read_hunk(&mut self, header: &str) -> Result<()> {
        let mut ranges = header.split(' ');
        let (Some(old), Some(new)) = (ranges.next(), ranges.next()) else {
            bail!("the hunk header `@@ {header}` has no two ranges");
        };
        let (_, old_count) = read_range(old, '-')?;
        let (start, count) = read_range(new, '+')?;
        self.unread = old_count + count;
        if let Some(path) = self.path.as_ref().filter(|_| count > 0) {
            self.changes
                .entry(path.clone())
                .or_default()
                .extend(start..start + count);
        }
        Ok(())
    }
}

fn read_new_path(name: &str) -> Result<Option<String>> {
    let name = name.trim_end_matches('\t');
    if name == "/dev/null" {
        return Ok(None);
    }
    if name.starts_with('"') {
        bail!("git quoted the path {name}; it cannot be matched with a file");
    }
    match name.strip_prefix("b/") {
        Some(path) => Ok(Some(path.to_string())),
        None => bail!("the path {name} does not start with b/"),
    }
}

/// `<sign><start>[,<count>]`: the count is 1 when it is left out.
fn read_range(text: &str, sign: char) -> Result<(usize, usize)> {
    let numbers = text
        .strip_prefix(sign)
        .with_context(|| format!("`{text}` does not start with {sign}"))?;
    let (start, count) = numbers.split_once(',').unwrap_or((numbers, "1"));
    let start = start
        .parse()
        .with_context(|| format!("`{text}` has no start"))?;
    let count = count
        .parse()
        .with_context(|| format!("`{text}` has no count"))?;
    Ok((start, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(diff: &str) -> Vec<(String, Vec<usize>)> {
        read_changed_lines(diff).unwrap().into_iter().collect()
    }

    fn header(path: &str) -> String {
        format!(
            "diff --git a/{path} b/{path}\nindex 1111111..2222222 100644\n--- a/{path}\n+++ b/{path}\n"
        )
    }

    #[test]
    fn reads_added_and_changed_lines() {
        let diff = format!(
            "{}@@ -3 +3,2 @@ fn run() {{\n-old\n+new\n+newer\n@@ -10,0 +12 @@\n+added\n",
            header("a.rs")
        );
        assert_eq!(changed(&diff), [("a.rs".to_string(), vec![3, 4, 12])]);
    }

    #[test]
    fn reads_several_files_and_paths_with_spaces() {
        let diff = format!(
            "{}@@ -1,0 +1 @@\n+x\n{}@@ -1 +1 @@\n-y\n+z\n",
            header("a.rs"),
            "diff --git a/b c.rs b/b c.rs\n--- a/b c.rs\t\n+++ b/b c.rs\t\n"
        );
        assert_eq!(
            changed(&diff),
            [
                ("a.rs".to_string(), vec![1]),
                ("b c.rs".to_string(), vec![1])
            ]
        );
    }

    #[test]
    fn ignores_deletions_renames_and_empty_diffs() {
        assert!(changed("").is_empty());
        let deleted = "diff --git a/a.rs b/a.rs\ndeleted file mode 100644\n--- a/a.rs\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-x\n-y\n";
        assert!(changed(deleted).is_empty());
        let only_deleted_lines = format!("{}@@ -4,2 +3,0 @@\n-x\n-y\n", header("a.rs"));
        assert!(changed(&only_deleted_lines).is_empty());
        let renamed = "diff --git a/a.rs b/sub/a.rs\nsimilarity index 100%\nrename from a.rs\nrename to sub/a.rs\n";
        assert!(changed(renamed).is_empty());
    }

    #[test]
    fn keeps_the_new_path_of_a_renamed_file_that_changed() {
        let diff = "diff --git a/a.rs b/sub/a.rs\nsimilarity index 90%\nrename from a.rs\nrename to sub/a.rs\nindex 1..2 100644\n--- a/a.rs\n+++ b/sub/a.rs\n@@ -2 +2 @@\n-x\n+y\n";
        assert_eq!(changed(diff), [("sub/a.rs".to_string(), vec![2])]);
    }

    #[test]
    fn does_not_read_an_added_line_that_looks_like_a_header() {
        let diff = format!(
            "{}@@ -0,0 +1,3 @@\n+++ b/other.rs\n+@@ -1 +9 @@\n+text\n\\ No newline at end of file\n",
            header("a.rs")
        );
        assert_eq!(changed(&diff), [("a.rs".to_string(), vec![1, 2, 3])]);
    }

    #[test]
    fn refuses_a_quoted_path_and_a_broken_header() {
        let quoted = "diff --git \"a/x\\ty.rs\" \"b/x\\ty.rs\"\n--- \"a/x\\ty.rs\"\n+++ \"b/x\\ty.rs\"\n@@ -1 +1 @@\n-a\n+b\n";
        assert!(read_changed_lines(quoted).is_err());
        let broken = format!("{}@@ nonsense @@\n", header("a.rs"));
        assert!(read_changed_lines(&broken).is_err());
    }
}
