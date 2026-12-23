//! Small pure line-diff renderer for showing proposed Containerfile changes.

enum DiffOp {
    Equal(String),
    Delete(String),
    Add(String),
}

fn line_diff(old: &[&str], new: &[&str]) -> Vec<DiffOp> {
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old.len() - prefix
        && suffix < new.len() - prefix
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &new[prefix..new.len() - suffix];
    let mut ops: Vec<DiffOp> = old[..prefix]
        .iter()
        .map(|line| DiffOp::Equal((*line).to_owned()))
        .collect();

    let cells = (old_mid.len() + 1)
        .checked_mul(new_mid.len() + 1)
        .unwrap_or(usize::MAX);
    if cells <= 4_000_000 {
        let rows = old_mid.len() + 1;
        let cols = new_mid.len() + 1;
        let mut table = vec![0u32; rows * cols];
        for i in (0..old_mid.len()).rev() {
            for j in (0..new_mid.len()).rev() {
                table[i * cols + j] = if old_mid[i] == new_mid[j] {
                    table[(i + 1) * cols + (j + 1)] + 1
                } else {
                    table[(i + 1) * cols + j].max(table[i * cols + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < old_mid.len() && j < new_mid.len() {
            if old_mid[i] == new_mid[j] {
                ops.push(DiffOp::Equal(old_mid[i].to_owned()));
                i += 1;
                j += 1;
            } else if table[(i + 1) * cols + j] >= table[i * cols + (j + 1)] {
                ops.push(DiffOp::Delete(old_mid[i].to_owned()));
                i += 1;
            } else {
                ops.push(DiffOp::Add(new_mid[j].to_owned()));
                j += 1;
            }
        }
        while i < old_mid.len() {
            ops.push(DiffOp::Delete(old_mid[i].to_owned()));
            i += 1;
        }
        while j < new_mid.len() {
            ops.push(DiffOp::Add(new_mid[j].to_owned()));
            j += 1;
        }
    } else {
        for line in old_mid {
            ops.push(DiffOp::Delete((*line).to_owned()));
        }
        for line in new_mid {
            ops.push(DiffOp::Add((*line).to_owned()));
        }
    }
    for line in &old[old.len() - suffix..] {
        ops.push(DiffOp::Equal((*line).to_owned()));
    }
    ops
}

/// Render a complete unified-style line diff (all context lines included).
pub fn render_line_diff(old: &str, new: &str, old_label: &str, new_label: &str) -> String {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut out = String::new();
    out.push_str(&format!("--- {old_label}\n+++ {new_label}\n"));
    out.push_str(&format!(
        "@@ -1,{} +1,{} @@\n",
        old_lines.len(),
        new_lines.len()
    ));
    for op in line_diff(&old_lines, &new_lines) {
        match op {
            DiffOp::Equal(line) => {
                out.push(' ');
                out.push_str(&line);
                out.push('\n');
            }
            DiffOp::Delete(line) => {
                out.push('-');
                out.push_str(&line);
                out.push('\n');
            }
            DiffOp::Add(line) => {
                out.push('+');
                out.push_str(&line);
                out.push('\n');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_diff_renders_unified_style_changes() {
        let diff = render_line_diff(
            "FROM scratch\nRUN echo old\n",
            "FROM scratch\nRUN echo new\n",
            "/config/Containerfile",
            "/config/Containerfile",
        );
        assert!(diff.starts_with("--- /config/Containerfile\n+++ /config/Containerfile\n"));
        assert!(diff.contains("@@ -1,2 +1,2 @@"), "{diff}");
        assert!(diff.contains(" FROM scratch\n"), "{diff}");
        assert!(diff.contains("-RUN echo old\n"), "{diff}");
        assert!(diff.contains("+RUN echo new\n"), "{diff}");

        let added = render_line_diff("", "FROM scratch\n", "/dev/null", "/new/Containerfile");
        assert!(added.contains("+FROM scratch\n"), "{added}");
    }
}
