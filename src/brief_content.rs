// Shared daily-brief content contract.
//
// The PostgreSQL runtime builds the rendered inputs from its own projections;
// this module owns the V2 document shape, the canonical validators that police
// polished output, and the polish prompt. It never touches the database, so the
// legacy `ai` module and the PostgreSQL engine validate content identically.

use std::collections::{HashMap, HashSet};

use url::Url;

use crate::release_links::{
    InternalReleaseRef, build_internal_brief_release_href_from_html_url, parse_internal_release_ref,
};

pub(crate) const PROJECT_UPDATES_HEADING: &str = "## 项目更新";
pub(crate) const SOCIAL_ACTIVITY_HEADING: &str = "## 获星与关注";
pub(crate) const STARS_HEADING: &str = "### 获星";
pub(crate) const FOLLOWS_HEADING: &str = "### 关注";
pub(crate) const EMPTY_PROJECT_UPDATES: &str = "- 本时间窗口内没有新的 Release。";
pub(crate) const EMPTY_REPO_STARS: &str = "- 本时间窗口内没有新的获星动态。";
pub(crate) const EMPTY_FOLLOWERS: &str = "- 本时间窗口内没有新的关注动态。";
pub(crate) const EMPTY_SOCIAL_ACTIVITY: &str = "- 本时间窗口内没有新的获星或关注动态。";

#[derive(Debug, Clone)]
pub(crate) struct SocialActivityDigest {
    pub(crate) kind: String,
    pub(crate) repo_full_name: Option<String>,
    pub(crate) actor_github_user_id: i64,
    pub(crate) actor_login: String,
    pub(crate) actor_html_url: Option<String>,
    pub(crate) occurred_at: String,
}

#[derive(Debug, Clone)]
pub(crate) struct ReleaseRendered {
    pub(crate) release_id: i64,
    pub(crate) title: String,
    pub(crate) html_url: String,
    pub(crate) published_at: String,
    pub(crate) is_prerelease: bool,
    pub(crate) reading_version: Option<String>,
    pub(crate) bullets: Vec<BriefReleaseChange>,
    pub(crate) status_label: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BriefReleaseChange {
    pub(crate) text: String,
    pub(crate) versions: Vec<String>,
    pub(crate) references: Vec<crate::translation_types::ReleaseReadingReference>,
}

pub(crate) fn brief_release_changes_from_reading(
    reading: &crate::translation_types::ReleaseReadingResult,
) -> Vec<BriefReleaseChange> {
    reading
        .changes
        .iter()
        .map(|change| BriefReleaseChange {
            text: sanitize_bullet_text(change.text.trim()),
            versions: change.versions.clone(),
            references: change.references.clone(),
        })
        .filter(|change| !change.text.is_empty())
        .collect()
}

#[derive(Debug)]
pub(crate) struct RepoRendered {
    pub(crate) full_name: String,
    pub(crate) releases: Vec<ReleaseRendered>,
}

#[derive(Debug, Clone)]
pub(crate) struct SocialActorRendered {
    pub(crate) actor_github_user_id: i64,
    pub(crate) login: String,
    pub(crate) html_url: Option<String>,
    pub(crate) latest_occurred_at: String,
}

#[derive(Debug)]
pub(crate) struct RepoStarRendered {
    pub(crate) full_name: String,
    pub(crate) actors: Vec<SocialActorRendered>,
    pub(crate) latest_occurred_at: String,
}

#[derive(Debug, Default)]
pub(crate) struct SocialSummaryRendered {
    pub(crate) repo_stars: Vec<RepoStarRendered>,
    pub(crate) followers: Vec<SocialActorRendered>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BriefReleaseSummaryState {
    Ready {
        version: String,
        changes: Vec<BriefReleaseChange>,
    },
    NoValue,
    Unavailable,
    Pending,
    Failed,
    Incompatible,
}

pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

pub(crate) fn first_markdown_link_text(markdown: &str) -> Option<&str> {
    let rest = markdown.strip_prefix('[')?;
    let text_end = rest.find("](")?;
    Some(&rest[..text_end])
}

pub(crate) fn escape_markdown_link_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\\' | '[' | ']' | '(' | ')') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

pub(crate) fn compact_link_label(raw: &str) -> String {
    if let Ok(parsed) = Url::parse(raw) {
        let host = parsed.host_str().unwrap_or_default();
        if host == "github.com" || host == "www.github.com" {
            let segments = parsed
                .path_segments()
                .map(|parts| parts.collect::<Vec<_>>())
                .unwrap_or_default();
            if segments.len() >= 4 {
                match segments[2] {
                    "pull" | "issues" if segments[3].chars().all(|ch| ch.is_ascii_digit()) => {
                        return format!("#{}", segments[3]);
                    }
                    "commit" => {
                        return segments[3].chars().take(7).collect();
                    }
                    "releases" if segments.get(3) == Some(&"tag") && segments.len() >= 5 => {
                        return truncate_chars(segments[4], 32);
                    }
                    _ => {}
                }
            }
            if segments.len() >= 3 && segments[2] == "releases" {
                return "releases".to_owned();
            }

            let fallback = parsed.path().trim_matches('/');
            if !fallback.is_empty() {
                return truncate_chars(fallback, 40);
            }
            return "github.com".to_owned();
        }

        let mut out = format!("{}{}", host, parsed.path());
        if let Some(q) = parsed.query() {
            out.push('?');
            out.push_str(q);
        }
        return truncate_chars(&out, 64);
    }
    truncate_chars(raw, 64)
}

pub(crate) fn is_allowed_github_url(raw: &str) -> bool {
    if raw.contains('…') {
        return false;
    }
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    host == "github.com" || host == "www.github.com" || host == "raw.githubusercontent.com"
}

pub(crate) fn is_allowed_markdown_link_target(raw: &str) -> bool {
    let target = raw.trim();
    parse_internal_release_ref(target).is_some() || is_allowed_github_url(target)
}

pub(crate) fn trim_url_suffix(raw: &str) -> (&str, &str) {
    let mut end = raw.len();
    while end > 0 {
        let Some(ch) = raw[..end].chars().next_back() else {
            break;
        };
        if matches!(
            ch,
            ')' | ']' | '}' | ',' | ';' | '.' | ':' | '!' | '?' | '"' | '\''
        ) {
            end -= ch.len_utf8();
            continue;
        }
        break;
    }
    (&raw[..end], &raw[end..])
}

pub(crate) fn sanitize_url_literals(markdown: &str) -> String {
    fn sanitize_candidate(raw: &str) -> String {
        let (url, suffix) = trim_url_suffix(raw);
        if url.is_empty() || is_allowed_markdown_link_target(url) {
            return raw.to_owned();
        }

        let mut out = compact_link_label(url);
        out.push_str(suffix);
        out
    }

    let mut out = String::with_capacity(markdown.len());
    let mut i = 0usize;

    while i < markdown.len() {
        let rest = &markdown[i..];

        if rest.starts_with('<')
            && let Some(end_rel) = rest.find('>')
        {
            let inner = &rest[1..end_rel];
            if inner.starts_with("https://") || inner.starts_with("http://") {
                out.push_str(&sanitize_candidate(inner));
                i += end_rel + 1;
                continue;
            }
        }

        if rest.starts_with("https://") || rest.starts_with("http://") {
            let end_rel = rest
                .char_indices()
                .find_map(|(idx, ch)| {
                    (idx > 0 && matches!(ch, ' ' | '\t' | '\n' | '\r' | '<' | '>' | '`'))
                        .then_some(idx)
                })
                .unwrap_or(rest.len());
            let raw = &rest[..end_rel];
            out.push_str(&sanitize_candidate(raw));
            i += end_rel;
            continue;
        }

        let mut chars = rest.chars();
        let ch = chars.next().expect("rest is non-empty");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

pub(crate) fn sanitize_markdown_links(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len());
    let mut i = 0usize;

    while i < markdown.len() {
        let rest = &markdown[i..];

        if rest.starts_with('[')
            && let Some(text_end_rel) = rest.find("](")
            && let Some(url_end_rel) = rest[text_end_rel + 2..].find(')')
        {
            let text_start = i + 1;
            let text_end = i + text_end_rel;
            let url_start = i + text_end_rel + 2;
            let url_end = url_start + url_end_rel;

            let text = &markdown[text_start..text_end];
            let target = &markdown[url_start..url_end];

            if is_allowed_markdown_link_target(target) {
                out.push_str(&markdown[i..=url_end]);
            } else {
                out.push_str(text);
            }
            i = url_end + 1;
            continue;
        }

        let mut chars = rest.chars();
        let ch = chars.next().expect("rest is non-empty");
        out.push(ch);
        i += ch.len_utf8();
    }

    sanitize_url_literals(&out)
}

pub(crate) fn strip_outer_markdown_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let Some((_, body_with_closing)) = rest.split_once('\n') else {
        return trimmed;
    };
    let Some(closing_start) = body_with_closing.rfind("\n```") else {
        return trimmed;
    };
    let closing = &body_with_closing[closing_start + 1..];
    if closing.trim() != "```" {
        return trimmed;
    }
    &body_with_closing[..closing_start]
}

pub(crate) fn markdown_has_heading(markdown: &str, heading: &str) -> bool {
    let mut in_fence = false;
    for line in markdown.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence && trimmed == heading {
            return true;
        }
    }
    false
}

pub(crate) fn brief_content_matches_v2_signature(markdown: &str) -> bool {
    let stripped = strip_outer_markdown_fence(markdown);
    markdown_has_heading(stripped, PROJECT_UPDATES_HEADING)
        && !markdown_has_heading(stripped, "## 概览")
}

pub(crate) fn trim_trailing_blank_lines<'a>(lines: &'a [&'a str]) -> &'a [&'a str] {
    let mut end = lines.len();
    while end > 0 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    &lines[..end]
}

pub(crate) fn first_markdown_link_target(line: &str) -> Option<&str> {
    let text_end = line.find("](")?;
    let rest = &line[text_end + 2..];
    let url_end = rest.find(')')?;
    Some(&rest[..url_end])
}

pub(crate) fn is_canonical_repo_heading_line(line: &str) -> bool {
    line.starts_with("### [")
        && first_markdown_link_target(line.trim_start_matches("### "))
            .is_some_and(|target| target.starts_with("https://github.com/"))
}

pub(crate) fn is_canonical_release_line(line: &str) -> bool {
    if !line.starts_with("- [") {
        return false;
    }

    let trimmed = line.trim_start_matches("- ");
    let Some(text_end) = trimmed.find("](") else {
        return false;
    };
    // The escaped title sits inside the primary link, so only the text after it
    // can carry the retired duplicate entry the polish contract forbids.
    if trimmed[text_end + 2..].contains("[GitHub Release](") {
        return false;
    }

    first_markdown_link_target(trimmed)
        .and_then(parse_internal_release_ref)
        .is_some()
}

pub(crate) fn is_canonical_release_detail_line(line: &str) -> bool {
    if !line.starts_with("  - ") || line.trim().len() <= 3 {
        return false;
    }
    let detail = line.trim_start_matches("  - ").trim();
    !["相关链接：", "来源：", "实现依据：", "发布原文："]
        .iter()
        .any(|prefix| detail.starts_with(prefix))
}

pub(crate) fn is_canonical_social_summary_line(line: &str) -> bool {
    line.starts_with("- ") && line.trim().len() > 2
}

pub(crate) fn is_social_empty_state_line(line: &str) -> bool {
    matches!(
        line.trim(),
        EMPTY_SOCIAL_ACTIVITY | EMPTY_REPO_STARS | EMPTY_FOLLOWERS
    )
}

pub(crate) fn brief_project_section_is_canonical(lines: &[&str]) -> bool {
    let lines = trim_trailing_blank_lines(lines);
    if lines.len() < 2 || !lines[0].trim().is_empty() {
        return false;
    }

    if lines[1] == EMPTY_PROJECT_UPDATES {
        return lines.len() == 2;
    }

    let mut i = 1usize;
    while i < lines.len() {
        if !is_canonical_repo_heading_line(lines[i]) {
            return false;
        }
        i += 1;

        if i >= lines.len() || !lines[i].trim().is_empty() {
            return false;
        }
        i += 1;

        if i >= lines.len() || !is_canonical_release_line(lines[i]) {
            return false;
        }

        loop {
            i += 1;
            while i < lines.len() && is_canonical_release_detail_line(lines[i]) {
                i += 1;
            }

            if i >= lines.len() {
                break;
            }

            if !lines[i].trim().is_empty() {
                if is_canonical_release_line(lines[i]) {
                    continue;
                }
                if is_canonical_repo_heading_line(lines[i]) {
                    break;
                }
                return false;
            }

            i += 1;
            if i >= lines.len() {
                return false;
            }
            if lines[i].trim().is_empty() || is_canonical_release_detail_line(lines[i]) {
                return false;
            }
            if is_canonical_release_line(lines[i]) {
                continue;
            }
            if is_canonical_repo_heading_line(lines[i]) {
                break;
            }
            return false;
        }
    }

    true
}

pub(crate) fn brief_social_section_is_canonical(lines: &[&str]) -> bool {
    let lines = trim_trailing_blank_lines(lines);
    if lines.len() < 2 || !lines[0].trim().is_empty() {
        return false;
    }

    // A window without stars or followers still carries the section, but only
    // the single whole-section empty state.
    if lines.len() == 2 {
        return lines[1].trim() == EMPTY_SOCIAL_ACTIVITY;
    }

    let mut i = 1usize;
    let mut saw_stars_section = false;
    let mut saw_follows_section = false;

    while i < lines.len() {
        if lines[i] == STARS_HEADING {
            if saw_stars_section || saw_follows_section {
                return false;
            }
            saw_stars_section = true;
        } else if lines[i] == FOLLOWS_HEADING {
            if !saw_stars_section || saw_follows_section {
                return false;
            }
            saw_follows_section = true;
        } else {
            return false;
        }

        i += 1;
        if i >= lines.len() || !lines[i].trim().is_empty() {
            return false;
        }
        i += 1;
        if i >= lines.len() || !is_canonical_social_summary_line(lines[i]) {
            return false;
        }

        let mut bullet_count = 0usize;
        let mut has_empty_state = false;
        while i < lines.len() && is_canonical_social_summary_line(lines[i]) {
            bullet_count += 1;
            has_empty_state |= is_social_empty_state_line(lines[i]);
            i += 1;
        }
        if has_empty_state && bullet_count != 1 {
            return false;
        }

        if i >= lines.len() {
            break;
        }
        if !lines[i].trim().is_empty() {
            return false;
        }
        i += 1;
        if i >= lines.len() {
            return false;
        }
    }

    saw_stars_section && saw_follows_section && i == lines.len()
}

pub(crate) fn brief_content_is_canonical(markdown: &str) -> bool {
    let stripped = strip_outer_markdown_fence(markdown);
    if !brief_content_matches_v2_signature(stripped) {
        return false;
    }

    let normalized = stripped.replace("\r\n", "\n");
    let lines = normalized.lines().collect::<Vec<_>>();
    let Some(project_idx) = lines
        .iter()
        .position(|line| line.trim() == PROJECT_UPDATES_HEADING)
    else {
        return false;
    };
    // The social section is mandatory: a document without it is not canonical.
    let Some(social_idx) = lines
        .iter()
        .position(|line| line.trim() == SOCIAL_ACTIVITY_HEADING)
    else {
        return false;
    };
    if project_idx != 0 {
        return false;
    }

    social_idx > project_idx
        && brief_project_section_is_canonical(&lines[project_idx + 1..social_idx])
        && brief_social_section_is_canonical(&lines[social_idx + 1..])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BriefReleaseBlock {
    pub(crate) repo_full_name: String,
    pub(crate) release_title: String,
    pub(crate) detail_lines: Vec<String>,
}

pub(crate) fn extract_brief_release_blocks(markdown: &str) -> Option<Vec<BriefReleaseBlock>> {
    let stripped = strip_outer_markdown_fence(markdown);
    let normalized = stripped.replace("\r\n", "\n");
    let lines = normalized.lines().collect::<Vec<_>>();
    let project_idx = lines
        .iter()
        .position(|line| line.trim() == PROJECT_UPDATES_HEADING)?;
    let social_idx = lines
        .iter()
        .position(|line| line.trim() == SOCIAL_ACTIVITY_HEADING)
        .unwrap_or(lines.len());
    let project_lines = trim_trailing_blank_lines(&lines[project_idx + 1..social_idx]);
    if project_lines.len() < 2 || !project_lines[0].trim().is_empty() {
        return None;
    }
    if project_lines[1] == EMPTY_PROJECT_UPDATES {
        return Some(Vec::new());
    }

    let mut blocks = Vec::new();
    let mut i = 1usize;
    while i < project_lines.len() {
        let repo_line = project_lines[i];
        if !is_canonical_repo_heading_line(repo_line) {
            return None;
        }
        let repo_full_name = first_markdown_link_text(repo_line.trim_start_matches("### "))?
            .trim()
            .to_owned();
        i += 1;
        if i >= project_lines.len() || !project_lines[i].trim().is_empty() {
            return None;
        }
        i += 1;

        loop {
            if i >= project_lines.len() || !is_canonical_release_line(project_lines[i]) {
                return None;
            }
            let release_title =
                first_markdown_link_text(project_lines[i].trim_start_matches("- "))?
                    .trim()
                    .to_owned();
            i += 1;

            let mut detail_lines = Vec::new();
            while i < project_lines.len() && is_canonical_release_detail_line(project_lines[i]) {
                detail_lines.push(
                    project_lines[i]
                        .trim_start_matches("  - ")
                        .trim()
                        .to_owned(),
                );
                i += 1;
            }
            blocks.push(BriefReleaseBlock {
                repo_full_name: repo_full_name.clone(),
                release_title,
                detail_lines,
            });

            if i >= project_lines.len() {
                break;
            }
            if !project_lines[i].trim().is_empty() {
                return None;
            }
            i += 1;
            if i >= project_lines.len() {
                return None;
            }
            if is_canonical_release_line(project_lines[i]) {
                continue;
            }
            if is_canonical_repo_heading_line(project_lines[i]) {
                break;
            }
            return None;
        }
    }

    Some(blocks)
}

pub(crate) fn brief_has_trivial_release_publish_summaries(markdown: &str) -> bool {
    extract_brief_release_blocks(markdown).is_some_and(|blocks| {
        blocks.into_iter().any(|block| {
            let repo_short_name = block
                .repo_full_name
                .rsplit('/')
                .next()
                .unwrap_or(block.repo_full_name.as_str())
                .trim()
                .to_ascii_lowercase();
            let release_title = block.release_title.trim().to_ascii_lowercase();
            block
                .detail_lines
                .into_iter()
                .filter(|line| !line.starts_with("相关链接："))
                .any(|line| {
                    let normalized = line.trim().to_ascii_lowercase();
                    matches!(
                        normalized.as_str(),
                        "版本发布" | "更新要点" | "发布说明" | "版本更新"
                    ) || normalized == format!("发布 {release_title}")
                        || normalized == format!("发布 {repo_short_name} {release_title}")
                })
        })
    })
}

pub(crate) fn preserves_release_link_sequence(source: &str, candidate: &str) -> bool {
    extract_internal_release_ref_sequence(source)
        == extract_internal_release_ref_sequence(candidate)
}

pub(crate) fn release_block_has_summary_details(block: &BriefReleaseBlock) -> bool {
    block.detail_lines.iter().any(|line| {
        !line.starts_with("相关链接：")
            && !line.starts_with("来源：")
            && !line.starts_with("实现依据：")
            && !line.starts_with("发布原文：")
            && !line.starts_with("阅读内容")
    })
}

pub(crate) fn brief_has_readable_release_change(markdown: &str) -> bool {
    extract_brief_release_blocks(markdown)
        .is_some_and(|blocks| blocks.iter().any(release_block_has_summary_details))
}

pub(crate) fn preserves_release_detail_presence(source: &str, candidate: &str) -> bool {
    let Some(source_blocks) = extract_brief_release_blocks(source) else {
        return false;
    };
    let Some(candidate_blocks) = extract_brief_release_blocks(candidate) else {
        return false;
    };
    if source_blocks.len() != candidate_blocks.len() {
        return false;
    }

    source_blocks
        .iter()
        .zip(candidate_blocks.iter())
        .all(|(source_block, candidate_block)| {
            source_block.repo_full_name == candidate_block.repo_full_name
                && source_block.release_title == candidate_block.release_title
                && release_block_has_summary_details(source_block)
                    == release_block_has_summary_details(candidate_block)
        })
}

pub(crate) fn brief_content_needs_refresh(markdown: &str) -> bool {
    let trimmed = markdown.trim();
    let stripped = strip_outer_markdown_fence(markdown);
    stripped != trimmed
        || !brief_content_is_canonical(stripped)
        || brief_has_trivial_release_publish_summaries(stripped)
}

pub(crate) fn strip_markdown_links_to_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < input.len() {
        let rest = &input[i..];

        if rest.starts_with('[')
            && let Some(text_end_rel) = rest.find("](")
            && let Some(url_end_rel) = rest[text_end_rel + 2..].find(')')
        {
            let text_start = i + 1;
            let text_end = i + text_end_rel;
            let url_start = i + text_end_rel + 2;
            let url_end = url_start + url_end_rel;
            let text = &input[text_start..text_end];
            out.push_str(text);
            i = url_end + 1;
            continue;
        }

        let mut chars = rest.chars();
        let ch = chars.next().expect("rest is non-empty");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

pub(crate) fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

pub(crate) fn sanitize_bullet_text(raw: &str) -> String {
    let normalized = raw.replace(['\r', '\n'], " ");
    let normalized = strip_markdown_links_to_text(&normalized);
    let normalized = strip_html_tags(&normalized);

    let mut out = Vec::new();
    for token in normalized.split_whitespace() {
        let candidate = token.trim_matches(|c: char| {
            matches!(
                c,
                ')' | '(' | '[' | ']' | '<' | '>' | ',' | ';' | '"' | '\'' | '.'
            )
        });

        if candidate.starts_with("https://") || candidate.starts_with("http://") {
            continue;
        }

        out.push(token.to_owned());
    }

    out.join(" ").trim().to_owned()
}

pub(crate) fn social_actor_markdown(actor: &SocialActorRendered) -> String {
    let label = format!("@{}", actor.login);
    match actor.html_url.as_deref() {
        Some(url) if is_allowed_github_url(url) => format!("[{label}]({url})"),
        _ => label,
    }
}

pub(crate) fn render_social_actor_list(
    actors: &[SocialActorRendered],
    max_visible: usize,
) -> String {
    let visible = actors
        .iter()
        .take(max_visible)
        .map(social_actor_markdown)
        .collect::<Vec<_>>();
    let visible_text = visible.join("、");
    if actors.len() > max_visible {
        let hidden = actors.len().saturating_sub(max_visible);
        format!("{visible_text} 等 {hidden} 人")
    } else {
        visible_text
    }
}

pub(crate) fn compare_desc_with_tiebreak(
    primary_left: &str,
    primary_right: &str,
    left_tie: &str,
    right_tie: &str,
) -> std::cmp::Ordering {
    primary_right
        .cmp(primary_left)
        .then_with(|| left_tie.cmp(right_tie))
}

pub(crate) fn build_social_summary(events: &[SocialActivityDigest]) -> SocialSummaryRendered {
    let mut repo_star_groups =
        HashMap::<String, (String, HashMap<i64, SocialActorRendered>)>::new();
    let mut followers = HashMap::<i64, SocialActorRendered>::new();

    for event in events {
        let actor = SocialActorRendered {
            actor_github_user_id: event.actor_github_user_id,
            login: event.actor_login.clone(),
            html_url: event.actor_html_url.clone(),
            latest_occurred_at: event.occurred_at.clone(),
        };

        match event.kind.as_str() {
            "repo_star_received" => {
                let repo_name = event
                    .repo_full_name
                    .clone()
                    .unwrap_or_else(|| "unknown/repo".to_owned());
                let (latest_occurred_at, actors) = repo_star_groups
                    .entry(repo_name.clone())
                    .or_insert_with(|| (String::new(), HashMap::new()));
                if event.occurred_at > *latest_occurred_at {
                    *latest_occurred_at = event.occurred_at.clone();
                }
                actors
                    .entry(actor.actor_github_user_id)
                    .and_modify(|existing| {
                        if actor.latest_occurred_at > existing.latest_occurred_at {
                            *existing = actor.clone();
                        }
                    })
                    .or_insert(actor);
            }
            "follower_received" => {
                followers
                    .entry(actor.actor_github_user_id)
                    .and_modify(|existing| {
                        if actor.latest_occurred_at > existing.latest_occurred_at {
                            *existing = actor.clone();
                        }
                    })
                    .or_insert(actor);
            }
            _ => {}
        }
    }

    let mut repo_stars = repo_star_groups
        .into_iter()
        .map(|(full_name, (latest_occurred_at, actors))| {
            let mut actors = actors.into_values().collect::<Vec<_>>();
            actors.sort_by(|left, right| {
                compare_desc_with_tiebreak(
                    &left.latest_occurred_at,
                    &right.latest_occurred_at,
                    &left.login,
                    &right.login,
                )
            });
            RepoStarRendered {
                full_name,
                actors,
                latest_occurred_at,
            }
        })
        .collect::<Vec<_>>();
    repo_stars.sort_by(|left, right| {
        compare_desc_with_tiebreak(
            &left.latest_occurred_at,
            &right.latest_occurred_at,
            &left.full_name,
            &right.full_name,
        )
    });

    let mut followers = followers.into_values().collect::<Vec<_>>();
    followers.sort_by(|left, right| {
        compare_desc_with_tiebreak(
            &left.latest_occurred_at,
            &right.latest_occurred_at,
            &left.login,
            &right.login,
        )
    });

    SocialSummaryRendered {
        repo_stars,
        followers,
    }
}

pub(crate) fn brief_release_state_label(state: &BriefReleaseSummaryState) -> Option<&'static str> {
    match state {
        BriefReleaseSummaryState::Pending => Some("阅读内容处理中"),
        BriefReleaseSummaryState::Failed => Some("阅读内容处理失败"),
        BriefReleaseSummaryState::Incompatible => Some("阅读内容格式不兼容"),
        BriefReleaseSummaryState::Unavailable => Some("阅读内容暂不可用"),
        BriefReleaseSummaryState::Ready { .. } | BriefReleaseSummaryState::NoValue => None,
    }
}

pub(crate) fn build_brief_markdown(
    repos: &[RepoRendered],
    social: &SocialSummaryRendered,
) -> String {
    let mut out = String::new();
    out.push_str(PROJECT_UPDATES_HEADING);
    out.push_str("\n\n");
    if repos.is_empty() {
        out.push_str(EMPTY_PROJECT_UPDATES);
        out.push('\n');
    } else {
        for repo in repos {
            out.push_str(&format!(
                "### [{}](https://github.com/{})\n\n",
                repo.full_name, repo.full_name
            ));

            for release in &repo.releases {
                let internal_link =
                    build_internal_brief_release_href_from_html_url(&release.html_url)
                        .unwrap_or_else(|| format!("/?tab=briefs&release={}", release.release_id));
                let prerelease_mark = if release.is_prerelease {
                    " · 预发布"
                } else {
                    ""
                };
                let title = escape_markdown_link_text(&release.title);

                out.push_str(&format!(
                    "- [{}]({}) · {}{}{}\n",
                    title,
                    internal_link,
                    release.published_at,
                    prerelease_mark,
                    release
                        .status_label
                        .map(|label| format!(" · {label}"))
                        .unwrap_or_default()
                ));

                for bullet in &release.bullets {
                    let versions = bullet
                        .versions
                        .iter()
                        .map(|version| version.trim())
                        .filter(|version| !version.is_empty())
                        .fold(Vec::<&str>::new(), |mut versions, version| {
                            if !versions.contains(&version) {
                                versions.push(version);
                            }
                            versions
                        });
                    let show_versions = !(versions.is_empty()
                        || (versions.len() == 1
                            && release
                                .reading_version
                                .as_deref()
                                .is_some_and(|current| current.trim() == versions[0])));
                    if show_versions {
                        let references = bullet
                            .references
                            .iter()
                            .filter_map(|reference| {
                                reference
                                    .label
                                    .as_deref()
                                    .map(|label| format!("[{label}]({})", reference.url))
                            })
                            .collect::<Vec<_>>();
                        let text = if references.is_empty() {
                            bullet.text.clone()
                        } else {
                            format!("{} {}", bullet.text, references.join(" "))
                        };
                        out.push_str(&format!("  - {}（{}）\n", text, versions.join("、")));
                    } else {
                        let references = bullet
                            .references
                            .iter()
                            .filter_map(|reference| {
                                reference
                                    .label
                                    .as_deref()
                                    .map(|label| format!("[{label}]({})", reference.url))
                            })
                            .collect::<Vec<_>>();
                        if references.is_empty() {
                            out.push_str(&format!("  - {}\n", bullet.text));
                        } else {
                            out.push_str(&format!(
                                "  - {} {}\n",
                                bullet.text,
                                references.join(" ")
                            ));
                        }
                    }
                }

                out.push('\n');
            }
        }
    }

    let has_repo_stars = !social.repo_stars.is_empty();
    let has_followers = !social.followers.is_empty();

    out.push('\n');
    out.push_str(SOCIAL_ACTIVITY_HEADING);
    out.push_str("\n\n");

    if !has_repo_stars && !has_followers {
        out.push_str(EMPTY_SOCIAL_ACTIVITY);
        out.push('\n');
        return out;
    }

    out.push_str(STARS_HEADING);
    out.push_str("\n\n");
    if has_repo_stars {
        for repo in &social.repo_stars {
            let actors = render_social_actor_list(&repo.actors, 4);
            out.push_str(&format!(
                "- [{}](https://github.com/{})：{}\n",
                repo.full_name, repo.full_name, actors
            ));
        }
    } else {
        out.push_str(EMPTY_REPO_STARS);
        out.push('\n');
    }

    out.push('\n');
    out.push_str(FOLLOWS_HEADING);
    out.push_str("\n\n");
    if has_followers {
        let actors = render_social_actor_list(&social.followers, 6);
        out.push_str(&format!("- {}\n", actors));
    } else {
        out.push_str(EMPTY_FOLLOWERS);
        out.push('\n');
    }

    out
}

pub(crate) fn extract_markdown_link_targets(markdown: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut i = 0usize;

    while i < markdown.len() {
        let rest = &markdown[i..];

        if rest.starts_with('[')
            && let Some(text_end_rel) = rest.find("](")
            && let Some(url_end_rel) = rest[text_end_rel + 2..].find(')')
        {
            let url_start = i + text_end_rel + 2;
            let url_end = url_start + url_end_rel;
            targets.push(markdown[url_start..url_end].to_owned());
            i = url_end + 1;
            continue;
        }

        let mut chars = rest.chars();
        let ch = chars.next().expect("rest is non-empty");
        i += ch.len_utf8();
    }

    targets
}

pub(crate) fn extract_internal_release_ref_sequence(markdown: &str) -> Vec<InternalReleaseRef> {
    let mut seen = HashSet::new();
    let mut refs = Vec::new();
    for target in extract_markdown_link_targets(markdown) {
        if let Some(reference) = parse_internal_release_ref(&target)
            && seen.insert(reference.clone())
        {
            refs.push(reference);
        }
    }

    refs
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SocialSummaryItems {
    pub(crate) has_section: bool,
    pub(crate) has_stars_section: bool,
    pub(crate) has_follows_section: bool,
    pub(crate) stars: Vec<String>,
    pub(crate) follows: Vec<String>,
}

pub(crate) fn extract_social_summary_items(markdown: &str) -> SocialSummaryItems {
    enum Section {
        None,
        Stars,
        Follows,
    }

    let mut section = Section::None;
    let mut items = SocialSummaryItems::default();
    for line in markdown.lines() {
        let trimmed = line.trim();
        match trimmed {
            SOCIAL_ACTIVITY_HEADING => {
                items.has_section = true;
                section = Section::None;
                continue;
            }
            STARS_HEADING => {
                items.has_section = true;
                items.has_stars_section = true;
                section = Section::Stars;
                continue;
            }
            FOLLOWS_HEADING => {
                items.has_section = true;
                items.has_follows_section = true;
                section = Section::Follows;
                continue;
            }
            _ if trimmed.starts_with("## ") => {
                section = Section::None;
                continue;
            }
            _ => {}
        }

        if !trimmed.starts_with("- ") {
            continue;
        }

        match section {
            Section::Stars => items.stars.push(trimmed.to_owned()),
            Section::Follows => items.follows.push(trimmed.to_owned()),
            Section::None => {}
        }
    }
    items
}

pub(crate) fn preserves_social_summary_items(source: &str, candidate: &str) -> bool {
    extract_social_summary_items(source) == extract_social_summary_items(candidate)
}

/// The whole-document polish prompt shared by every brief generator. The
/// social-structure rule is derived from the deterministic document so the
/// model never invents or drops a section the canonical renderer did not emit.
pub(crate) fn build_brief_polish_prompt(markdown: &str) -> String {
    let social_structure_rule = match extract_social_summary_items(markdown) {
        SocialSummaryItems {
            has_section: true,
            has_stars_section: true,
            has_follows_section: true,
            ..
        } => {
            "2) 保留“## 项目更新”和“## 获星与关注”两个章节，并同时保留“### 获星”“### 关注”两个小节；"
        }
        SocialSummaryItems {
            has_section: true,
            has_stars_section: true,
            has_follows_section: false,
            ..
        } => {
            "2) 保留“## 项目更新”和“## 获星与关注”两个章节；社交摘要里只能保留“### 获星”小节，禁止新增“### 关注”；"
        }
        SocialSummaryItems {
            has_section: true,
            has_stars_section: false,
            has_follows_section: true,
            ..
        } => {
            "2) 保留“## 项目更新”和“## 获星与关注”两个章节；社交摘要里只能保留“### 关注”小节，禁止新增“### 获星”；"
        }
        _ => {
            "2) 只保留原文已有章节；若原文没有“## 获星与关注”章节，禁止新增任何社交摘要章节或小节；"
        }
    };
    format!(
        "请在不删减任何 release 条目与社交摘要的前提下，对下面日报做一次统一润色。\n\n硬性要求：\n1) 保留 release 条目的站内详情链接原样（尤其 /owner/repo/releases/tag/<tag>?from=briefs）；日报只保留这个站内主入口，禁止新增或保留 GitHub Release、发布原文、compare 等重复入口；禁止新增“相关链接”“来源”“实现依据”区块；\n{social_structure_rule}\n3) 默认使用简体中文优化可读性；技术术语、代码标识符、commit type、包名、API 名、项目名、版本号和原始标题可以保留英文；\n4) 不要输出 markdown code block，也不要把整篇内容包进 ```markdown ```；\n5) 不新增编造事实；\n6) release 与 repo 的顺序必须保持不变；\n7) 必须严格保持 Markdown 层级：仓库标题保持 `### [repo](...)`；每条 release 保持顶层 `- [title](/owner/repo/releases/tag/<tag>?from=briefs)`；release 下已有的真实变化保持为缩进两个空格的子 bullet `  - ...`；\n8) 若某条 release 原文没有任何子 bullet，润色后也必须保持没有子 bullet；禁止补写“发布 xxx”“版本发布”“更新要点”之类空泛内容；\n9) 不得把 release 下的子 bullet 改写成普通段落、硬换行文本或空行分隔；\n10) 除章节、仓库标题、release block 之间已有的单个空行外，不得新增额外空行；\n11) 你只能改写既有 bullet 的措辞、去重或压缩重复表达，不能改结构。\n\n日报原文：\n{markdown}",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brief_reading_keeps_all_structured_changes_for_daily_rendering() {
        let reading = crate::translation_types::ReleaseReadingResult {
            version: "v1.2.3".to_owned(),
            outcome: "changes".to_owned(),
            title: Some("具体改动".to_owned()),
            changes: (1..=6)
                .map(|index| crate::translation_types::ReleaseReadingChange {
                    text: format!("变更 {index}"),
                    versions: vec!["v1.2.3".to_owned()],
                    references: Vec::new(),
                })
                .collect(),
            machine_materials: Vec::new(),
            evidence: Vec::new(),
        };

        let changes = brief_release_changes_from_reading(&reading);

        assert_eq!(changes.len(), 6);
        assert_eq!(
            changes.last().map(|change| change.text.as_str()),
            Some("变更 6")
        );
    }

    #[test]
    fn daily_rendering_normalizes_component_versions() {
        let repo = RepoRendered {
            full_name: "acme/rocket".to_owned(),
            releases: vec![ReleaseRendered {
                release_id: 42,
                title: "v1.2.0".to_owned(),
                html_url: "https://github.com/acme/rocket/releases/tag/v1.2.0".to_owned(),
                published_at: "2026-10-27T00:00:00Z".to_owned(),
                is_prerelease: false,
                reading_version: Some("v1.2.0".to_owned()),
                bullets: vec![BriefReleaseChange {
                    text: "拆分测试夹具".to_owned(),
                    versions: vec![
                        " v1.2.0 ".to_owned(),
                        "v1.2.0".to_owned(),
                        "v1.1.9".to_owned(),
                    ],
                    references: Vec::new(),
                }],
                status_label: None,
            }],
        };

        let markdown = build_brief_markdown(&[repo], &SocialSummaryRendered::default());
        assert!(markdown.contains("拆分测试夹具（v1.2.0、v1.1.9）"));
        assert!(!markdown.contains("v1.2.0、v1.2.0"));
    }

    #[test]
    fn sanitize_markdown_links_strips_disallowed_bare_urls() {
        let markdown = "- details: https://example.com/acme/releases?foo=bar";
        let sanitized = sanitize_markdown_links(markdown);
        assert!(!sanitized.contains("https://example.com"));
        assert!(sanitized.contains("example.com/acme/releases?foo=bar"));
    }

    #[test]
    fn sanitize_markdown_links_strips_disallowed_angle_autolinks() {
        let markdown = "- mirror: <https://example.com/acme/releases>";
        let sanitized = sanitize_markdown_links(markdown);
        assert!(!sanitized.contains("https://example.com"));
        assert!(sanitized.contains("example.com/acme/releases"));
    }

    #[test]
    fn sanitize_markdown_links_keeps_allowed_bare_github_urls() {
        let markdown = "- ref: https://github.com/acme/app/releases/tag/v1.2.3";
        let sanitized = sanitize_markdown_links(markdown);
        assert_eq!(sanitized, markdown);
    }

    #[test]
    fn compact_link_label_shortens_github_prs_and_commits() {
        assert_eq!(
            compact_link_label("https://github.com/acme/app/pull/13840"),
            "#13840"
        );
        assert_eq!(
            compact_link_label("https://github.com/acme/app/issues/42"),
            "#42"
        );
        assert_eq!(
            compact_link_label("https://github.com/acme/app/commit/4d8f459e7869d3e0"),
            "4d8f459"
        );
    }

    #[test]
    fn render_social_actor_list_reports_hidden_count_only() {
        let actors = (0..7)
            .map(|index| SocialActorRendered {
                actor_github_user_id: i64::from(index + 1),
                login: format!("user{}", index + 1),
                html_url: None,
                latest_occurred_at: format!("2026-03-0{}T12:00:00Z", (index % 9) + 1),
            })
            .collect::<Vec<_>>();

        assert_eq!(
            render_social_actor_list(&actors, 4),
            "@user1、@user2、@user3、@user4 等 3 人"
        );
    }

    #[test]
    fn brief_content_needs_refresh_detects_overview_and_outer_fence() {
        assert!(brief_content_needs_refresh(
            "## 概览\n\n## 项目更新\n\n- foo\n"
        ));
        assert!(brief_content_needs_refresh(
            "```markdown\n## 项目更新\n\n- foo\n\n## 获星与关注\n\n### 获星\n\n- bar\n\n### 关注\n\n- baz\n```"
        ));
        assert!(brief_content_needs_refresh(
            "## 项目更新\n\n### [acme/rocket](https://github.com/acme/rocket)\n\n- [v1.0.0](/?tab=briefs&release=42) · 2026-03-06T12:00:00Z · [GitHub Release](https://github.com/acme/rocket/releases/tag/v1.0.0)  \n  fix: keep formatting stable  \n  related: paragraph drift\n\n## 获星与关注\n\n### 获星\n\n- 本时间窗口内没有新的获星动态。\n\n### 关注\n\n- 本时间窗口内没有新的关注动态。\n"
        ));
        assert!(brief_content_needs_refresh(
            "## 项目更新\n\n### [IvanLi-CN/tuckmark](https://github.com/IvanLi-CN/tuckmark)\n\n- [v0.5.2](/IvanLi-CN/tuckmark/releases/tag/v0.5.2?from=briefs) · 2026-07-18T23:49:57Z · [GitHub Release](https://github.com/IvanLi-CN/tuckmark/releases/tag/v0.5.2)\n  - 发布 Tuckmark v0.5.2\n"
        ));
        assert!(brief_content_needs_refresh(
            "## 项目更新\n\n### [acme/rocket](https://github.com/acme/rocket)\n\n- [v1.0.0](/?tab=briefs&release=42) · 2026-03-06T12:00:00Z\n  - fix: keep formatting stable\n  - 相关链接：[4d8f459](https://github.com/acme/rocket/commit/4d8f459)\n"
        ));
        assert!(!brief_content_needs_refresh(
            "## 项目更新\n\n### [acme/rocket](https://github.com/acme/rocket)\n\n- [v1.0.0](/?tab=briefs&release=42) · 2026-03-06T12:00:00Z\n  - fix: keep formatting stable\n\n## 获星与关注\n\n### 获星\n\n- 本时间窗口内没有新的获星动态。\n\n### 关注\n\n- 本时间窗口内没有新的关注动态。\n"
        ));
    }

    #[test]
    fn preserves_social_summary_items_rejects_missing_social_bullets() {
        let source = concat!(
            "## 项目更新

- foo

",
            "## 获星与关注

",
            "### 获星

",
            "- [acme/rocket](https://github.com/acme/rocket)：@alice、@bob

",
            "### 关注

",
            "- @carol
"
        );
        let candidate = concat!(
            "## 项目更新

- foo

",
            "## 获星与关注

",
            "### 获星

",
            "- [acme/rocket](https://github.com/acme/rocket)：@alice、@bob

",
            "### 关注

",
            "- 本时间窗口内没有新的关注动态。
"
        );

        assert!(!preserves_social_summary_items(source, candidate));
        assert!(preserves_social_summary_items(source, source));
    }

    #[test]
    fn preserves_social_summary_items_rejects_adding_empty_social_sections() {
        let source = concat!("## 项目更新\n\n", "- 本时间窗口内没有新的 Release。\n",);
        let candidate = concat!(
            "## 项目更新\n\n",
            "- 本时间窗口内没有新的 Release。\n\n",
            "## 获星与关注\n\n",
            "### 关注\n\n",
            "- 本时间窗口内没有新的关注动态。\n",
        );

        assert!(!preserves_social_summary_items(source, candidate));
    }

    /// A Release whose title reads `GitHub Release` is the one title that could
    /// be mistaken for the retired duplicate entry: the engine's own line must
    /// stay canonical, refresh-stable and polish-acceptable.
    #[test]
    fn a_release_titled_github_release_stays_canonical() {
        let repo = RepoRendered {
            full_name: "acme/rocket".to_owned(),
            releases: vec![ReleaseRendered {
                release_id: 42,
                title: "GitHub Release".to_owned(),
                html_url: "https://github.com/acme/rocket/releases/tag/v1.0".to_owned(),
                published_at: "2026-02-20T09:00:00Z".to_owned(),
                is_prerelease: false,
                reading_version: None,
                bullets: vec![BriefReleaseChange {
                    text: "修复若干问题".to_owned(),
                    versions: Vec::new(),
                    references: Vec::new(),
                }],
                status_label: None,
            }],
        };

        let markdown = build_brief_markdown(&[repo], &SocialSummaryRendered::default());
        assert!(markdown.contains("- [GitHub Release]("));
        assert!(brief_content_is_canonical(&markdown));
        assert!(!brief_content_needs_refresh(&markdown));
        assert!(preserves_release_detail_presence(&markdown, &markdown));
    }

    #[test]
    fn build_brief_markdown_escapes_release_title_link_text() {
        let repo = RepoRendered {
            full_name: "acme/rocket".to_owned(),
            releases: vec![ReleaseRendered {
                release_id: 42,
                title: "v1.0 [beta](rc)".to_owned(),
                html_url: "https://github.com/acme/rocket/releases/tag/v1.0".to_owned(),
                published_at: "2026-02-20T09:00:00Z".to_owned(),
                is_prerelease: false,
                reading_version: None,
                bullets: vec![BriefReleaseChange {
                    text: "修复若干问题".to_owned(),
                    versions: Vec::new(),
                    references: Vec::new(),
                }],
                status_label: None,
            }],
        };

        let markdown = build_brief_markdown(&[repo], &SocialSummaryRendered::default());
        assert!(markdown.contains(&format!(
            "- [v1.0 \\[beta\\]\\(rc\\)]({})",
            build_internal_brief_release_href_from_html_url(
                "https://github.com/acme/rocket/releases/tag/v1.0"
            )
            .expect("canonical brief href"),
        )));
        assert!(markdown.contains("## 获星与关注"));
    }

    #[test]
    fn build_brief_markdown_keeps_processing_state_outside_release_body() {
        let repo = RepoRendered {
            full_name: "acme/rocket".to_owned(),
            releases: vec![ReleaseRendered {
                release_id: 42,
                title: "v1.0".to_owned(),
                html_url: "https://github.com/acme/rocket/releases/tag/v1.0".to_owned(),
                published_at: "2026-02-20T09:00:00Z".to_owned(),
                is_prerelease: false,
                reading_version: None,
                bullets: Vec::new(),
                status_label: Some("阅读内容处理中"),
            }],
        };

        let markdown = build_brief_markdown(&[repo], &SocialSummaryRendered::default());
        assert!(markdown.contains("· 阅读内容处理中\n"));
        assert!(!markdown.contains("[GitHub Release]"));
        assert!(!markdown.contains("  - 阅读内容处理中"));
    }

    #[test]
    fn build_brief_markdown_renders_stars_and_followers() {
        let social = SocialSummaryRendered {
            repo_stars: vec![RepoStarRendered {
                full_name: "acme/rocket".to_owned(),
                actors: vec![
                    SocialActorRendered {
                        actor_github_user_id: 1,
                        login: "alice".to_owned(),
                        html_url: Some("https://github.com/alice".to_owned()),
                        latest_occurred_at: "2026-02-20T10:00:00Z".to_owned(),
                    },
                    SocialActorRendered {
                        actor_github_user_id: 2,
                        login: "bob".to_owned(),
                        html_url: Some("https://github.com/bob".to_owned()),
                        latest_occurred_at: "2026-02-20T09:00:00Z".to_owned(),
                    },
                ],
                latest_occurred_at: "2026-02-20T10:00:00Z".to_owned(),
            }],
            followers: vec![SocialActorRendered {
                actor_github_user_id: 3,
                login: "carol".to_owned(),
                html_url: Some("https://github.com/carol".to_owned()),
                latest_occurred_at: "2026-02-20T08:00:00Z".to_owned(),
            }],
        };

        let markdown = build_brief_markdown(&[], &social);
        assert!(markdown.contains(EMPTY_PROJECT_UPDATES));
        assert!(
            markdown
                .contains("### 获星\n\n- [acme/rocket](https://github.com/acme/rocket)：[@alice]")
        );
        assert!(markdown.contains("### 关注\n\n- [@carol](https://github.com/carol)"));
        assert!(!markdown.contains(EMPTY_REPO_STARS));
        assert!(!markdown.contains(EMPTY_FOLLOWERS));
    }

    #[test]
    fn build_brief_markdown_renders_social_empty_state_without_activity() {
        let markdown = build_brief_markdown(&[], &SocialSummaryRendered::default());
        assert!(markdown.contains(EMPTY_PROJECT_UPDATES));
        assert!(markdown.contains(&format!("## 获星与关注\n\n{}\n", EMPTY_SOCIAL_ACTIVITY)));
        assert!(!markdown.contains(STARS_HEADING));
        assert!(!markdown.contains(FOLLOWS_HEADING));
    }

    #[test]
    fn build_brief_markdown_renders_stars_only_with_empty_followers_state() {
        let social = SocialSummaryRendered {
            repo_stars: vec![RepoStarRendered {
                full_name: "acme/rocket".to_owned(),
                actors: vec![SocialActorRendered {
                    actor_github_user_id: 1,
                    login: "alice".to_owned(),
                    html_url: Some("https://github.com/alice".to_owned()),
                    latest_occurred_at: "2026-02-20T10:00:00Z".to_owned(),
                }],
                latest_occurred_at: "2026-02-20T10:00:00Z".to_owned(),
            }],
            followers: Vec::new(),
        };

        let markdown = build_brief_markdown(&[], &social);
        assert!(
            markdown
                .contains("### 获星\n\n- [acme/rocket](https://github.com/acme/rocket)：[@alice]")
        );
        assert!(markdown.contains(&format!("{}\n\n{}\n", FOLLOWS_HEADING, EMPTY_FOLLOWERS)));
        assert!(!markdown.contains(EMPTY_SOCIAL_ACTIVITY));
        assert!(brief_content_is_canonical(&markdown));
    }

    #[test]
    fn build_brief_markdown_renders_followers_only_with_empty_stars_state() {
        let social = SocialSummaryRendered {
            repo_stars: Vec::new(),
            followers: vec![SocialActorRendered {
                actor_github_user_id: 3,
                login: "carol".to_owned(),
                html_url: Some("https://github.com/carol".to_owned()),
                latest_occurred_at: "2026-02-20T08:00:00Z".to_owned(),
            }],
        };

        let markdown = build_brief_markdown(&[], &social);
        assert!(markdown.contains(&format!("{}\n\n{}\n", STARS_HEADING, EMPTY_REPO_STARS)));
        assert!(markdown.contains("### 关注\n\n- [@carol](https://github.com/carol)"));
        assert!(!markdown.contains(EMPTY_SOCIAL_ACTIVITY));
        assert!(brief_content_is_canonical(&markdown));
    }

    #[test]
    fn brief_content_is_canonical_accepts_each_social_shape() {
        let project = "## 项目更新\n\n### [acme/rocket](https://github.com/acme/rocket)\n\n- [v1.0.0](/?tab=briefs&release=42) · 2026-03-06T12:00:00Z\n";
        let stars = "### 获星\n\n- [acme/rocket](https://github.com/acme/rocket)：[@alice](https://github.com/alice)\n";
        let follows = "### 关注\n\n- [@carol](https://github.com/carol)\n";
        let shapes = [
            format!("{project}\n{SOCIAL_ACTIVITY_HEADING}\n\n{stars}\n{follows}"),
            format!(
                "{project}\n{SOCIAL_ACTIVITY_HEADING}\n\n{stars}\n{FOLLOWS_HEADING}\n\n{EMPTY_FOLLOWERS}\n"
            ),
            format!(
                "{project}\n{SOCIAL_ACTIVITY_HEADING}\n\n{STARS_HEADING}\n\n{EMPTY_REPO_STARS}\n\n{follows}"
            ),
            format!("{project}\n{SOCIAL_ACTIVITY_HEADING}\n\n{EMPTY_SOCIAL_ACTIVITY}\n"),
        ];

        for shape in shapes {
            assert!(brief_content_is_canonical(&shape), "rejected: {shape}");
        }
    }

    #[test]
    fn brief_content_is_canonical_rejects_missing_or_reordered_social_section() {
        let project = "## 项目更新\n\n### [acme/rocket](https://github.com/acme/rocket)\n\n- [v1.0.0](/?tab=briefs&release=42) · 2026-03-06T12:00:00Z\n";
        assert!(!brief_content_is_canonical(project));
        assert!(!brief_content_is_canonical(&format!(
            "{project}\n{SOCIAL_ACTIVITY_HEADING}\n\n{FOLLOWS_HEADING}\n\n- [@carol](https://github.com/carol)\n\n{STARS_HEADING}\n\n- [@alice](https://github.com/alice)\n"
        )));
    }
}
