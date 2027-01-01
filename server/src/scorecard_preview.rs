//! Unfurl a view-only link without the fragment that opens the full scorecard.
use crate::{
    AppState,
    error::{ApiError, ApiResult},
    manual::{ShareKey, SharedSheet, shared_sheet},
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
};
use resvg::{tiny_skia, usvg};
use tokio::sync::Semaphore;
use uuid::Uuid;

const HEADERS: [(&str, &str); 4] = [
    ("cache-control", "no-store"),
    ("x-robots-tag", "noindex, nofollow, noarchive"),
    ("referrer-policy", "no-referrer"),
    (
        "content-security-policy",
        "default-src 'none'; script-src 'self'; style-src 'self'; frame-ancestors 'none'; base-uri 'none'",
    ),
];
const MAX_ROWS: usize = 5;

struct Score {
    player: String,
    place: i32,
    total: i64,
}

struct Preview {
    game: &'static str,
    title: String,
    counts: String,
    highlights: String,
    scores: Vec<Score>,
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn count(n: usize, label: &str) -> String {
    format!("{n} {label}{}", if n == 1 { "" } else { "s" })
}

// Only count explicit marks for real seats. Older sheets may have just scores.
fn highlights(shared: &SharedSheet) -> String {
    if shared.sheet.game != "flip7" {
        return String::new();
    }
    let mut busts = 0;
    let mut freezes = 0;
    let mut sevens = 0;
    for round in &shared.rounds {
        let mut flipped = false;
        for (seat, _) in &shared.sheet.players {
            let entry = &round["entries"][seat];
            busts += usize::from(entry["bust"] == true);
            freezes += usize::from(entry["frozen"] == true);
            flipped |= entry["flip7"] == true;
        }
        sevens += usize::from(flipped);
    }
    [(busts, "bust"), (freezes, "freeze"), (sevens, "Flip 7")]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, label)| count(n, label))
        .collect::<Vec<_>>()
        .join(" · ")
}

async fn lookup(state: &AppState, id: Uuid) -> ApiResult<Option<Preview>> {
    let Some(shared) = shared_sheet(state, ShareKey::Preview(id)).await? else {
        return Ok(None);
    };
    let sheet = &shared.sheet;
    let mut seats: Vec<_> = (0..sheet.players.len()).collect();
    seats.sort_by_key(|&i| sheet.places[i]);
    let mut counts = format!(
        "{} · {}",
        count(seats.len(), "player"),
        count(sheet.rounds, "round")
    );
    // A recorder may have kept score without playing, or finished below the cutoff.
    if !seats
        .iter()
        .take(MAX_ROWS)
        .any(|&i| Some(&sheet.players[i].0) == shared.seat.as_ref())
    {
        counts.push_str(&format!(" · Shared by {}", escape(&shared.name)));
    }
    Ok(Some(Preview {
        game: sheet.game,
        title: format!("{} scorecard", escape(&shared.game_name)),
        counts,
        highlights: highlights(&shared),
        scores: seats
            .into_iter()
            .map(|i| Score {
                player: escape(&sheet.players[i].1),
                place: sheet.places[i],
                total: sheet.totals[i],
            })
            .collect(),
    }))
}

pub async fn page(State(state): State<AppState>, Path(id): Path<Uuid>) -> ApiResult<Response> {
    let Some(preview) = lookup(&state, id).await? else {
        let unavailable = Html(
            r#"<!doctype html><html lang="en">
            <meta name="viewport" content="width=device-width,initial-scale=1">
            <title>Scorecard unavailable</title><p>This scorecard is no longer shared.</p></html>"#,
        );
        return Ok((StatusCode::NOT_FOUND, HEADERS, unavailable).into_response());
    };
    let image = format!(
        "{}/accounts/scorecard/{id}/scores.png",
        state.config.public_origin
    );
    let html = preview.html(&image);
    Ok((HEADERS, Html(html)).into_response())
}

impl Preview {
    fn html(&self, image: &str) -> String {
        let Self {
            game,
            title,
            counts,
            highlights,
            scores,
        } = self;
        let mut description = counts.clone();
        for score in scores.iter().take(MAX_ROWS) {
            description.push_str(&format!(" · {}: {}", score.player, score.total));
        }
        if scores.len() > MAX_ROWS {
            description.push_str(&format!(" · +{} more", scores.len() - MAX_ROWS));
        }
        if !highlights.is_empty() {
            description.push_str(&format!(" · {highlights}"));
        }
        let rows = scores
            .iter()
            .map(|s| {
                format!(
                    "<li><span>#{} · {}</span><strong>{}</strong></li>",
                    s.place, s.player, s.total
                )
            })
            .collect::<String>();
        format!(
            r#"<!doctype html>
<html lang="en"><head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title}</title>
<meta name="description" content="{description}">
<meta name="robots" content="noindex, nofollow, noarchive">
<meta property="og:type" content="website">
<meta property="og:site_name" content="danteb games">
<meta property="og:title" content="{title}">
<meta property="og:description" content="{description}">
<meta property="og:image" content="{image}">
<meta property="og:image:type" content="image/png">
<meta property="og:image:width" content="1200">
<meta property="og:image:height" content="630">
<meta property="og:image:alt" content="{title}: {description}">
<meta name="twitter:card" content="summary_large_image">
<meta name="twitter:title" content="{title}">
<meta name="twitter:description" content="{description}">
<meta name="twitter:image" content="{image}">
<meta name="twitter:image:alt" content="{title}: {description}">
<script defer src="/accounts/static/scorecard-preview.js"></script>
<link rel="stylesheet" href="/accounts/static/accounts.css">
</head><body data-scorecard="/{game}/scorecard/shared"><main>
<h1>{title}</h1><p>{counts}</p>
<section class="card"><h2>Final scores</h2><ol class="method-list">{rows}</ol>{highlights}</section>
<p>Open the complete link with JavaScript enabled to see every round.</p>
</main></body></html>"#
        )
    }

    fn svg(&self) -> String {
        let (color, icon) = match self.game {
            "flip7" => ("#2c2560", include_str!("../static/games/flip7.svg")),
            "skyjo" => ("#115e59", include_str!("../static/games/skyjo.svg")),
            "fivecrowns" => ("#1f4d40", include_str!("../static/games/fivecrowns.svg")),
            "rage" => ("#a80f26", include_str!("../static/games/rage.svg")),
            _ => ("#3f4cd4", include_str!("../static/games/game.svg")),
        };
        let icon = icon.replacen(
            "<svg ",
            r#"<svg x="60" y="40" width="108" height="108" "#,
            1,
        );
        let subtitle_size = if self.counts.len() > 46 { 25 } else { 32 };
        let mut svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="630">
            <rect width="1200" height="630" fill="{color}"/>
            <rect x="54" y="34" width="120" height="120" rx="30" fill="white"/>{icon}
            <text x="202" y="91" font-size="60" fill="white">{}</text>
            <text x="205" y="139" font-size="{subtitle_size}" fill="white" opacity="0.85">{}</text>"##,
            self.title, self.counts
        );
        let shown = self.scores.len().min(MAX_ROWS);
        let more = self.scores.len() - shown;
        let mut footer = self.highlights.clone();
        if more > 0 {
            if !footer.is_empty() {
                footer.push_str(" · ");
            }
            footer.push_str(&format!("+{}", count(more, "player")));
        }
        let step = if footer.is_empty() { 420 } else { 370 } / shown;
        let size = (step / 2).min(68);
        for (i, score) in self.scores.iter().take(shown).enumerate() {
            let Score {
                player,
                place,
                total,
            } = score;
            let y = 185 + i * step;
            let height = step - 10;
            let baseline = height / 2 + size / 3;
            let fill = if *place == 1 { "#ffda78" } else { "#ffffff" };
            // Leave space for both a 20-character account name and a signed total.
            let available = 860 - total.to_string().len() * size * 3 / 5;
            let name_size = size.min(available * 9 / (player.len().max(1) * 10));
            let name_y = height / 2 + name_size / 3;
            svg.push_str(&format!(
                r##"<g transform="translate(54 {y})" fill="#17243a" font-size="{size}">
                <rect width="1092" height="{height}" rx="22" fill="{fill}"/>
                <text x="78" y="{baseline}" text-anchor="middle" fill="{color}">#{place}</text>
                <text x="160" y="{name_y}" font-size="{name_size}">{player}</text>
                <text x="1048" y="{baseline}" text-anchor="end">{total}</text>
            </g>"##
            ));
        }
        if !footer.is_empty() {
            svg.push_str(&format!(r#"<text x="600" y="593" text-anchor="middle" font-size="34" fill="white">{footer}</text>"#));
        }
        svg.push_str("</svg>");
        svg
    }

    fn png(&self) -> anyhow::Result<Vec<u8>> {
        let resolvers = usvg::Resolvers {
            font: &PreviewFont,
            ..Default::default()
        };
        let tree = usvg::Tree::from_str(&self.svg(), &usvg::Options::default(), &resolvers)?;
        let mut pixmap = tiny_skia::Pixmap::new(1200, 630).unwrap();
        resvg::render(&tree, tiny_skia::Transform::default(), &mut pixmap.as_mut());
        Ok(pixmap.encode_png()?)
    }
}

// The production image has no system fonts.
struct PreviewFont;
impl usvg::FontResolver for PreviewFont {
    fn select_font(&self, _: &usvg::Font) -> Option<usvg::FontKey> {
        Some(usvg::FontKey(0))
    }
    fn select_fallback(
        &self,
        _: char,
        _: &usvg::Font,
        _: &[usvg::FontKey],
    ) -> Option<usvg::FontKey> {
        None
    }
    fn load(&self, _: usvg::FontKey) -> Option<usvg::FontData> {
        Some(usvg::FontData::new(ttf_noto_sans::BOLD, 0))
    }
}

pub async fn image(State(state): State<AppState>, Path(id): Path<Uuid>) -> ApiResult<Response> {
    let Some(preview) = lookup(&state, id).await? else {
        return Ok((StatusCode::NOT_FOUND, HEADERS).into_response());
    };
    // Bound CPU and memory even if many crawlers fetch the same card at once.
    static RENDERS: Semaphore = Semaphore::const_new(2);
    let permit = RENDERS.acquire().await.unwrap();
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        preview.png()
    })
    .await;
    let png = result
        .map_err(anyhow::Error::from)
        .and_then(|png| png)
        .map_err(|error| {
            tracing::error!(%error, "scorecard preview failed");
            ApiError(StatusCode::INTERNAL_SERVER_ERROR, "preview_failed".into())
        })?;
    Ok((HEADERS, [("content-type", "image/png")], png).into_response())
}

#[test]
fn large_tables_fit_the_image_and_keep_all_scores_in_the_page() {
    let preview = Preview {
        game: "skyjo",
        title: escape("Skyjo & friends <test>"),
        counts: "20 players · 100 rounds".into(),
        highlights: String::new(),
        scores: (1..=20)
            .map(|player| Score {
                player: format!("Player {player}"),
                place: player,
                total: i64::from(player) - 100,
            })
            .collect(),
    };
    let html = preview.html("https://games.example.test/scores.png");
    assert!(html.contains("Skyjo &amp; friends &lt;test&gt;"));
    assert!(html.contains("Player 5: -95 · +15 more"));
    assert!(html.contains("Player 20</span><strong>-80"));
    let svg = preview.svg();
    assert!(svg.contains("+15 players") && !svg.contains("Player 6"));
    assert!(preview.png().is_ok());
}
