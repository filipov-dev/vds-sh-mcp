//! `vds-sh-mcp toolsets` — список наборов инструментов для настроек.

use vds_sh_api::spec::{operations, toolsets};

use crate::clients::EXE_STEM;

pub fn run() -> anyhow::Result<()> {
    print!("{}", render());
    Ok(())
}

/// Таблица: slug, число инструментов, описание.
fn render() -> String {
    let width = toolsets()
        .iter()
        .map(|t| t.slug.len())
        .max()
        .unwrap_or(0)
        .max("TOOLSET".len());
    let mut out = format!("{:<width$}  TOOLS  DESCRIPTION\n", "TOOLSET");
    for toolset in toolsets() {
        let count = operations()
            .iter()
            .filter(|op| op.toolset == toolset.slug)
            .count();
        out.push_str(&format!(
            "{:<width$}  {count:>5}  {}\n",
            toolset.slug, toolset.description
        ));
    }
    out.push_str(&format!(
        "\nChoose the toolsets of a profile in `{EXE_STEM} ui`. Tools above the allowed access \
         level stay hidden regardless of toolsets; `api_search` and `api_request` are always \
         registered.\n"
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_all_toolsets() {
        let text = render();
        assert!(text.starts_with("TOOLSET"));
        for slug in ["servers", "billing", "orders"] {
            assert!(text.contains(slug), "{text}");
        }
    }
}
