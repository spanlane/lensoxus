use lenscore::SourceLocation;

/// Primary HTML attribute emitted by `dioxus-rsx` (`source-locations` feature) for element source coordinates.
pub const DX_SOURCE_ATTR: &str = "data-dx-source";

/// Primary HTML attribute emitted by `dioxus-rsx` (`source-locations` feature) for component provenance.
pub const DX_COMPONENT_ATTR: &str = "data-dx-component";

/// Manual/fallback HTML attribute for element source coordinates (`file:line:column` or `file:line`).
pub const LENS_SOURCE_ATTR: &str = "data-lens-source";

/// Manual/fallback HTML attribute for component provenance.
pub const LENS_COMPONENT_ATTR: &str = "data-lens-component";

/// Borrowed source-location attributes extracted from a single UI node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NodeSourceAttrs<'a> {
    pub dx_source: Option<&'a str>,
    pub lens_source: Option<&'a str>,
    pub dx_component: Option<&'a str>,
    pub lens_component: Option<&'a str>,
}

impl<'a> From<(Option<&'a str>, Option<&'a str>, Option<&'a str>, Option<&'a str>)>
    for NodeSourceAttrs<'a>
{
    fn from(
        (dx_source, lens_source, dx_component, lens_component): (
            Option<&'a str>,
            Option<&'a str>,
            Option<&'a str>,
            Option<&'a str>,
        ),
    ) -> Self {
        Self {
            dx_source,
            lens_source,
            dx_component,
            lens_component,
        }
    }
}

#[inline]
fn parse_u32_digits(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

#[inline]
fn is_windows_drive_split(head: &str, middle: &str) -> bool {
    head.len() == 1
        && head.as_bytes()[0].is_ascii_alphabetic()
        && (middle.starts_with('/') || middle.starts_with('\\'))
}

#[inline]
fn normalize_file_path(raw_file: &str) -> Option<String> {
    let trimmed = raw_file.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.replace('\\', "/"))
}

/// Parses a `file:line:column` or `file:line` source string strictly from the right
/// (`rsplit_once(':')` twice) so Windows drive-letter colons (e.g. `C:\workspace\src\app.rs:42:9`
/// and `C:/workspace/src/app.rs:42:9`) are preserved with `\` normalized to `/`.
///
/// Rejects empty file paths, `line == 0`, and non-numeric line/column segments (`None`).
pub fn parse_source_location(raw: &str) -> Option<SourceLocation> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (prefix, last_part) = trimmed.rsplit_once(':')?;
    let last_num = parse_u32_digits(last_part)?;

    let (raw_file, line, column) = match prefix.rsplit_once(':') {
        Some((head, middle)) => {
            if let Some(line_num) = parse_u32_digits(middle) {
                (head, line_num, Some(last_num))
            } else if is_windows_drive_split(head, middle) {
                (prefix, last_num, None)
            } else {
                return None;
            }
        }
        None => (prefix, last_num, None),
    };

    if line == 0 {
        return None;
    }

    let file = normalize_file_path(raw_file)?;

    Some(SourceLocation {
        file,
        line,
        column,
        component_stack: Vec::new(),
    })
}

fn split_top_level_path_segments(input: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let bytes = input.as_bytes();
    let mut depth: usize = 0;
    let mut start = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'<' | b'(' | b'[' | b'{' => {
                depth = depth.saturating_add(1);
                i += 1;
            }
            b'>' | b')' | b']' | b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b':' if depth == 0 && i + 1 < bytes.len() && bytes[i + 1] == b':' => {
                let seg = input[start..i].trim();
                if !seg.is_empty() {
                    segments.push(seg);
                }
                i += 2;
                start = i;
            }
            _ => {
                i += 1;
            }
        }
    }

    let tail = input[start..].trim();
    if !tail.is_empty() {
        segments.push(tail);
    }

    segments
}

#[inline]
fn is_synthetic_component_segment(segment: &str) -> bool {
    segment.starts_with("__Dioxus")
        || segment == "{{closure}}"
        || (segment.starts_with("{{closure") && segment.ends_with("}}"))
}

/// Normalizes a Rust `core::any::type_name` or manual component attribute into a clean
/// component name by stripping trailing `::__Dioxus*` marker segments and `::{{closure}}`
/// segments while keeping generic arguments intact and never panicking on empty/malformed input.
pub fn normalize_component_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut segments = split_top_level_path_segments(trimmed);
    while let Some(last) = segments.last().copied() {
        if is_synthetic_component_segment(last) {
            segments.pop();
        } else {
            break;
        }
    }

    let candidate = segments.last().copied()?.trim();
    if candidate.is_empty() {
        return None;
    }

    Some(candidate.to_string())
}

/// Builds a [`lenscore::SourceLocation`] from a chain of node attributes ordered
/// **inner-to-outer** (hit element first, followed by parent, grandparent, ..., root).
///
/// Precedence & aggregation rules:
/// - **Source coordinates**: picks the innermost node carrying a valid source, preferring
///   `data-dx-source` over `data-lens-source` on each node (falling back to `data-lens-source`
///   if `data-dx-source` is missing or malformed). If the hit node has neither, walks up to
///   the nearest ancestor carrying a valid source.
/// - **Component stack**: collects normalized component names across the entire chain,
///   preferring `data-dx-component` over `data-lens-component` on each node, reverses to
///   **outer-to-inner** order, and deduplicates consecutive identical entries.
/// - Returns `None` if no node in `chain` provides a valid source location.
pub fn build_source_location_from_chain<'a, I, T>(chain: I) -> Option<SourceLocation>
where
    I: IntoIterator<Item = T>,
    T: Into<NodeSourceAttrs<'a>>,
{
    let mut innermost_source: Option<SourceLocation> = None;
    let mut inner_to_outer_components: Vec<String> = Vec::new();

    for item in chain {
        let attrs: NodeSourceAttrs<'a> = item.into();

        if innermost_source.is_none() {
            innermost_source = attrs
                .dx_source
                .and_then(parse_source_location)
                .or_else(|| attrs.lens_source.and_then(parse_source_location));
        }

        if let Some(component) = attrs
            .dx_component
            .and_then(normalize_component_name)
            .or_else(|| attrs.lens_component.and_then(normalize_component_name))
        {
            inner_to_outer_components.push(component);
        }
    }

    let mut loc = innermost_source?;

    let mut component_stack: Vec<String> = Vec::with_capacity(inner_to_outer_components.len());
    for comp in inner_to_outer_components.into_iter().rev() {
        if component_stack.last().map(String::as_str) != Some(comp.as_str()) {
            component_stack.push(comp);
        }
    }
    loc.component_stack = component_stack;

    Some(loc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fm_w3_3_parse_windows_and_unix_source_locations() {
        let win_backslash =
            parse_source_location(r"C:\workspace\src\app.rs:42:9").expect("win backslash path");
        assert_eq!(win_backslash.file, "C:/workspace/src/app.rs");
        assert_eq!(win_backslash.line, 42);
        assert_eq!(win_backslash.column, Some(9));
        assert!(win_backslash.component_stack.is_empty());

        let win_forward =
            parse_source_location("C:/workspace/src/app.rs:42:9").expect("win forward path");
        assert_eq!(win_forward.file, "C:/workspace/src/app.rs");
        assert_eq!(win_forward.line, 42);
        assert_eq!(win_forward.column, Some(9));

        let win_line_only =
            parse_source_location(r"D:\repo\ui\button.rs:17").expect("win file:line");
        assert_eq!(win_line_only.file, "D:/repo/ui/button.rs");
        assert_eq!(win_line_only.line, 17);
        assert_eq!(win_line_only.column, None);

        let unix = parse_source_location("/Volumes/SSD/src/app.rs:10:5").expect("unix path");
        assert_eq!(unix.file, "/Volumes/SSD/src/app.rs");
        assert_eq!(unix.line, 10);
        assert_eq!(unix.column, Some(5));

        let relative_line_only =
            parse_source_location("src/components/card.rs:88").expect("relative file:line");
        assert_eq!(relative_line_only.file, "src/components/card.rs");
        assert_eq!(relative_line_only.line, 88);
        assert_eq!(relative_line_only.column, None);
    }

    #[test]
    fn fm_w3_3_rejects_malformed_source_locations() {
        let invalid_cases = [
            "",
            "   ",
            "no-colon",
            "file.rs:abc:1",
            "file.rs:42:abc",
            "file.rs:0:5",
            "file.rs:0",
            ":42:9",
            ":42",
            "   :42:9",
            "src/app.rs:42:",
            "src/app.rs:+42:1",
            "src/app.rs:-1:1",
            r"C:\workspace\src\app.rs:abc:9",
            "a:b:42",
        ];

        for raw in invalid_cases {
            assert_eq!(
                parse_source_location(raw),
                None,
                "expected None for malformed source location {raw:?}"
            );
        }
    }

    #[test]
    fn normalize_component_name_handles_dioxus_type_names_and_generics() {
        assert_eq!(
            normalize_component_name("my_crate::ui::NavBar::__DioxusAttr0").as_deref(),
            Some("NavBar")
        );
        assert_eq!(
            normalize_component_name("my_crate::pages::App::{{closure}}::__DioxusComponent")
                .as_deref(),
            Some("App")
        );
        assert_eq!(
            normalize_component_name("my_crate::pages::App::{{closure#0}}::__DioxusAttr3")
                .as_deref(),
            Some("App")
        );
        assert_eq!(
            normalize_component_name(
                "my_crate::components::GenericBox<alloc::string::String>::__DioxusAttr0"
            )
            .as_deref(),
            Some("GenericBox<alloc::string::String>")
        );
        assert_eq!(
            normalize_component_name("  ActionButton  ").as_deref(),
            Some("ActionButton")
        );
        assert_eq!(normalize_component_name(""), None);
        assert_eq!(normalize_component_name("   "), None);
        assert_eq!(normalize_component_name("::"), None);
        assert_eq!(normalize_component_name("__DioxusAttr0"), None);
        assert_eq!(normalize_component_name("{{closure}}"), None);
    }

    #[test]
    fn build_source_location_chain_precedence_ancestor_walk_and_dedup() {
        // Inner-to-outer chain:
        // 0: <span> (no source, no component)
        // 1: <button> (both dx_source and lens_source -> dx wins; duplicate Card component)
        // 2: <div class="card"> (dx_source + dx_component & lens_component -> dx wins)
        // 3: <section> (lens_component only -> fallback used; repeated App collapsed)
        // 4: <main> (dx_component App)
        let chain = [
            (None, None, None, None),
            (
                Some(r"C:\repo\src\card.rs:42:9"),
                Some("src/fallback.rs:1:1"),
                Some("demo::Card::__DioxusAttr1"),
                Some("LegacyCard"),
            ),
            (
                Some("src/card.rs:10:5"),
                None,
                Some("demo::Card::{{closure}}::__DioxusAttr0"),
                Some("LegacyCardOuter"),
            ),
            (None, None, None, Some("App")),
            (
                Some("src/app.rs:5:1"),
                None,
                Some("demo::App::__DioxusAttr0"),
                None,
            ),
        ];

        let loc = build_source_location_from_chain(chain).expect("resolved location");
        assert_eq!(loc.file, "C:/repo/src/card.rs");
        assert_eq!(loc.line, 42);
        assert_eq!(loc.column, Some(9));
        assert_eq!(loc.component_stack, vec!["App", "Card"]);
    }

    #[test]
    fn build_source_location_falls_back_when_dx_source_is_malformed_and_preserves_recursive_stack() {
        // Recursive component stack: TreeNode -> List -> TreeNode (non-consecutive preserved)
        let chain = [
            NodeSourceAttrs {
                dx_source: Some("malformed-no-colon"),
                lens_source: Some("src/tree.rs:30:12"),
                dx_component: Some("demo::TreeNode::__DioxusAttr2"),
                lens_component: None,
            },
            NodeSourceAttrs {
                dx_source: None,
                lens_source: None,
                dx_component: Some("demo::List::__DioxusAttr1"),
                lens_component: None,
            },
            NodeSourceAttrs {
                dx_source: Some("src/tree.rs:5:1"),
                lens_source: None,
                dx_component: Some("demo::TreeNode::__DioxusAttr0"),
                lens_component: None,
            },
        ];

        let loc = build_source_location_from_chain(chain).expect("fallback to lens_source");
        assert_eq!(loc.file, "src/tree.rs");
        assert_eq!(loc.line, 30);
        assert_eq!(loc.column, Some(12));
        assert_eq!(loc.component_stack, vec!["TreeNode", "List", "TreeNode"]);

        // Chain with components only (no valid source anywhere) returns None.
        let no_source = [NodeSourceAttrs {
            dx_source: None,
            lens_source: Some("bad:line:col"),
            dx_component: Some("demo::App::__Dioxus0"),
            lens_component: None,
        }];
        assert_eq!(build_source_location_from_chain(no_source), None);
    }
}
