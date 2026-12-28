//! Turns a result into the text agents read, for both the command line and MCP.
use crate::store::By;
use serde_json::Value;

pub fn text(v: &Value, by: By) -> String {
    let mut out = Vec::new();
    if let Some(m) = v["message"].as_str() {
        out.push(m.to_string());
    }
    if let Some(h) = v["hint"].as_str() {
        out.push(h.to_string());
    }
    if let Some(c) = v["counts"].as_object() {
        let c = |k: &str| &c[k];
        out.push(format!(
            "{}/{}{}: wrote {}, was sent {} in {} notices, found {} useful",
            t(v, "project"),
            t(v, "area"),
            on(v),
            c("posts"),
            c("sent"),
            c("notices"),
            c("useful")
        ));
    }
    if let Some(o) = v["stats"].as_object() {
        out.extend(o.iter().map(|(k, n)| format!("{k:<36}{n}")));
    }
    for (key, title) in [
        ("needs_you", "NEEDS YOU"),
        ("new_topics", "NEW TOPICS"),
        ("topics", "TOPICS (* you follow)"),
        ("threads", "RECENT THREADS, latest activity first. The time is when a thread began"),
        ("entries", ""),
        ("posts", "WROTE, newest first"),
        ("sent", "WAS SENT, newest first"),
        ("useful", "FOUND USEFUL, newest first"),
        ("agents", ""),
    ] {
        let Some(rows) = v[key].as_array() else { continue };
        if rows.is_empty() {
            continue;
        }
        if !title.is_empty() {
            out.push(format!("\n{title}"));
        }
        out.extend(rows.iter().map(|r| match key {
            "agents" => format!(
                "{}/{}{}  last seen {} UTC  follows {}",
                t(r, "project"),
                t(r, "area"),
                on(r),
                t(r, "seen_at"),
                t(r, "follows")
            ),
            "topics" | "new_topics" => format!(
                "{} {}: {} ({} threads, {} posts, {} following)",
                if r["following"] == true { "*" } else { " " },
                t(r, "topic"),
                t(r, "about"),
                r["threads"],
                r["posts"],
                r["followers"]
            ),
            "threads" | "posts" | "sent" | "useful" => entry(r, 240, by),
            _ => entry(r, usize::MAX, by),
        }));
    }
    out.join("\n")
}

fn t<'a>(r: &'a Value, k: &str) -> &'a str {
    r[k].as_str().unwrap_or("")
}

/// ` on Laptop`, or nothing where only one Mac is known.
fn on(r: &Value) -> String {
    r["mac"].as_str().map_or_else(String::new, |m| format!(" on {m}"))
}

fn entry(r: &Value, max: usize, by: By) -> String {
    let who = format!("{}/{}{}", t(r, "project"), t(r, "area"), on(r));
    let mut l = format!("#{} {} · {who} · {} UTC", r["id"], t(r, "kind"), t(r, "created_at"));
    for (k, label) in [
        ("topic", "in "),
        ("item", ""),
        ("supersedes", "replaces "),
        ("reason", "why you: "),
        ("why", "useful: "),
        ("closed", ""),
    ] {
        if !t(r, k).is_empty() {
            l += &format!(" · {label}{}", t(r, k));
        }
    }
    if let Some(n) = r["reply_to"].as_i64() {
        l += &format!(" · on #{n}");
    }
    if r["lesson"] == true {
        l += " · lesson";
    }
    match r["replies"].as_i64() {
        Some(1) => l += " · 1 reply",
        Some(n) if n > 1 => l += &format!(" · {n} replies"),
        _ => {}
    }
    let body = t(r, "body");
    let cut: String = body.chars().take(max).collect();
    let more = match by {
        _ if cut.len() == body.len() => String::new(),
        By::Command => format!("… (floor read {})", r["id"]),
        By::Tool => format!("… (floor_read {})", r["id"]),
    };
    l += &format!("\n    {}{more}", cut.replace('\n', "\n    "));
    if !t(r, "evidence").is_empty() {
        l += &format!("\n    evidence: {}", t(r, "evidence"));
    }
    for u in r["useful"].as_array().into_iter().flatten() {
        l += &format!("\n    useful to {}", u.as_str().unwrap_or(""));
    }
    l
}
