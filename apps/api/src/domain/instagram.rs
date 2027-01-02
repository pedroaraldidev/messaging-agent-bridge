//! Publicações do Instagram: tipos de post, as regras da Meta para cada um e o estado do post.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Limites da API de publicação do Instagram.
pub const MAX_CAPTION_CHARS: usize = 2200;
pub const MAX_HASHTAGS: usize = 30;
pub const MAX_MENTIONS: usize = 20;
pub const MIN_CAROUSEL_ITEMS: usize = 2;
pub const MAX_CAROUSEL_ITEMS: usize = 10;
/// Tamanho da capa de reel, em pixels (largura x altura, 9:16).
pub const COVER_WIDTH: u32 = 1080;
pub const COVER_HEIGHT: u32 = 1920;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PostKind {
    /// Uma foto no feed.
    Image,
    /// De 2 a 10 fotos ou vídeos no feed.
    Carousel,
    /// Um vídeo como reel.
    Reel,
    /// Uma foto ou um vídeo nos stories (sem legenda).
    Story,
}

/// Uma mídia do post: uma URL pública `https://` que o Instagram baixa na hora de publicar, ou o
/// caminho completo de um arquivo nesta máquina (o bridge entrega o arquivo na hora).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaItem {
    pub url: String,
    #[serde(default)]
    pub video: bool,
}

impl MediaItem {
    /// Caminho do arquivo nesta máquina, quando a mídia não é uma URL.
    pub fn local_path(&self) -> Option<&Path> {
        let url = self.url.as_str();
        (!url.starts_with("https://") && !url.starts_with("http://")).then(|| Path::new(url))
    }
}

/// De onde o Instagram pega um vídeo: de uma URL pública ou de um arquivo enviado direto à Meta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Url(String),
    File(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "status",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum PostStatus {
    Scheduled,
    Publishing,
    Published {
        media_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permalink: Option<String>,
        published_at: i64,
    },
    Failed {
        error: String,
    },
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Post {
    pub id: String,
    pub kind: PostKind,
    pub media: Vec<MediaItem>,
    #[serde(default)]
    pub caption: String,
    /// Quando publicar, em segundos Unix.
    pub scheduled_at: i64,
    pub created_at: i64,
    #[serde(flatten)]
    pub status: PostStatus,
    /// Permissão para publicar. Com a aprovação ligada, só sai post aprovado.
    #[serde(default)]
    pub approval: Approval,
    /// Quando o pedido de aprovação foi enviado (segundos Unix).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_requested_at: Option<i64>,
    /// Capa do reel: caminho completo de um JPEG 1080x1920 nesta máquina. Ausente, o Instagram
    /// usa o `thumb_offset` ou o primeiro quadro do vídeo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    /// Por que o reel saiu sem a capa pedida (o link público da capa não abriu).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_error: Option<String>,
}

/// Decisão sobre publicar um post.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(
    tag = "state",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum Approval {
    #[default]
    Pending,
    Approved {
        by: String,
        at: i64,
    },
    Rejected {
        by: String,
        at: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

/// Post em alta numa hashtag (pesquisa do nicho), com o engajamento que a Meta mostra.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrendPost {
    pub hashtag: String,
    pub id: String,
    pub caption: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permalink: Option<String>,
    pub likes: u64,
    pub comments: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

impl TrendPost {
    /// Engajamento para ordenar: comentário vale mais que curtida.
    pub fn score(&self) -> u64 {
        self.likes + 3 * self.comments
    }
}

/// Conta profissional ligada ao token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstagramAccount {
    pub user_id: String,
    pub username: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub followers: Option<u64>,
    /// Posts publicados pela API nas últimas 24 h e o limite (a Meta permite 100).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_used: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_total: Option<u64>,
}

/// Um contêiner de mídia, o passo antes de publicar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerRequest {
    /// Foto do feed, ou item de carrossel (`carousel_item`, sem legenda).
    Image {
        url: String,
        caption: Option<String>,
        carousel_item: bool,
    },
    /// Vídeo dentro de um carrossel.
    CarouselVideo { source: Source },
    Reel {
        source: Source,
        caption: Option<String>,
        /// Link público da capa (`cover_url`); ausente, o Instagram escolhe o quadro.
        cover_url: Option<String>,
    },
    /// Story com foto (sempre por URL) ou vídeo.
    Story { source: Source, video: bool },
    Carousel {
        children: Vec<String>,
        caption: Option<String>,
    },
}

/// Processamento de um contêiner pelo Instagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerState {
    InProgress,
    Finished,
    Published,
    Expired,
    Error(String),
}

/// Confere o post contra as regras do Instagram. A mensagem de erro vai para quem pediu.
pub fn validate(kind: PostKind, media: &[MediaItem], caption: &str) -> Result<(), String> {
    if media.is_empty() {
        return Err("informe pelo menos uma mídia".into());
    }
    if let Some(item) = media
        .iter()
        .find(|m| !m.url.starts_with("https://") && !m.local_path().is_some_and(Path::is_absolute))
    {
        return Err(format!(
            "a mídia precisa ser uma URL pública https:// ou o caminho completo de um arquivo nesta máquina (recebi {})",
            short(&item.url)
        ));
    }
    match kind {
        PostKind::Image if media.len() != 1 || media[0].video => {
            return Err("post de foto leva exatamente uma foto".into());
        }
        PostKind::Reel if media.len() != 1 || !media[0].video => {
            return Err("reel leva exatamente um vídeo".into());
        }
        PostKind::Story if media.len() != 1 => {
            return Err("story leva exatamente uma foto ou um vídeo".into());
        }
        PostKind::Story if !caption.trim().is_empty() => {
            return Err("stories não têm legenda".into());
        }
        PostKind::Carousel if !(MIN_CAROUSEL_ITEMS..=MAX_CAROUSEL_ITEMS).contains(&media.len()) => {
            return Err(format!(
                "carrossel leva de {MIN_CAROUSEL_ITEMS} a {MAX_CAROUSEL_ITEMS} mídias (recebi {})",
                media.len()
            ));
        }
        _ => {}
    }
    let chars = caption.chars().count();
    if chars > MAX_CAPTION_CHARS {
        return Err(format!(
            "legenda com {chars} caracteres: o Instagram aceita até {MAX_CAPTION_CHARS}"
        ));
    }
    let hashtags = count_tags(caption, '#');
    if hashtags > MAX_HASHTAGS {
        return Err(format!(
            "legenda com {hashtags} hashtags: o Instagram aceita até {MAX_HASHTAGS}"
        ));
    }
    let mentions = count_tags(caption, '@');
    if mentions > MAX_MENTIONS {
        return Err(format!(
            "legenda com {mentions} menções: o Instagram aceita até {MAX_MENTIONS}"
        ));
    }
    Ok(())
}

/// Confere a capa: só reel tem, e ela é o caminho completo de um arquivo `.jpg`/`.jpeg` nesta
/// máquina. O conteúdo (JPEG 1080x1920) é conferido por quem lê o disco, com [`jpeg_size`].
pub fn validate_cover(kind: PostKind, cover: Option<&str>) -> Result<(), String> {
    let Some(cover) = cover else {
        return Ok(());
    };
    if kind != PostKind::Reel {
        return Err("só reel tem capa (cover)".into());
    }
    let path = Path::new(cover);
    if cover.starts_with("https://") || cover.starts_with("http://") || !path.is_absolute() {
        return Err(format!(
            "a capa precisa ser o caminho completo de um JPEG nesta máquina (recebi {})",
            short(cover)
        ));
    }
    let jpeg = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"));
    if !jpeg {
        return Err(format!(
            "a capa precisa ser um arquivo .jpg ou .jpeg (recebi {})",
            short(cover)
        ));
    }
    Ok(())
}

/// Largura e altura de um JPEG, lidas do cabeçalho do quadro (SOF). `None` se não for JPEG ou o
/// cabeçalho não aparecer.
pub fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut i = 2;
    loop {
        if *bytes.get(i)? != 0xFF {
            return None;
        }
        // Bytes 0xFF extras antes do marcador são preenchimento.
        while *bytes.get(i)? == 0xFF {
            i += 1;
        }
        let marker = *bytes.get(i)?;
        i += 1;
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        let len = usize::from(u16::from_be_bytes([*bytes.get(i)?, *bytes.get(i + 1)?]));
        let sof = (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if sof {
            let height = u16::from_be_bytes([*bytes.get(i + 3)?, *bytes.get(i + 4)?]);
            let width = u16::from_be_bytes([*bytes.get(i + 5)?, *bytes.get(i + 6)?]);
            return Some((u32::from(width), u32::from(height)));
        }
        if len < 2 {
            return None;
        }
        i += len;
    }
}

/// `#tag` ou `@perfil`: o símbolo seguido de letra, número ou `_`.
fn count_tags(text: &str, symbol: char) -> usize {
    let chars: Vec<char> = text.chars().collect();
    chars
        .windows(2)
        .filter(|pair| pair[0] == symbol && (pair[1].is_alphanumeric() || pair[1] == '_'))
        .count()
}

fn short(url: &str) -> String {
    let cut: String = url.chars().take(60).collect();
    if cut.len() < url.len() {
        format!("{cut}…")
    } else {
        cut
    }
}

/// Data e hora ISO 8601 com fuso (`2027-01-05T18:00:00-03:00`, `2027-01-05T21:00Z`) em segundos
/// Unix. Sem fuso é `None`: o bridge não adivinha o fuso de quem pediu.
pub fn parse_time(text: &str) -> Option<i64> {
    let t = text.trim();
    let sep = t.as_bytes().get(10).copied()?;
    if t.get(4..5)? != "-" || t.get(7..8)? != "-" || !(sep == b'T' || sep == b't' || sep == b' ') {
        return None;
    }
    let year = digits(t, 0..4)?;
    let month = digits(t, 5..7)?;
    let day = digits(t, 8..10)?;
    let hour = digits(t, 11..13)?;
    if t.get(13..14)? != ":" {
        return None;
    }
    let minute = digits(t, 14..16)?;
    let mut rest = t.get(16..)?;
    let mut second = 0;
    if let Some(after) = rest.strip_prefix(':') {
        second = digits(after, 0..2)?;
        rest = after.get(2..)?;
    }
    if let Some(after) = rest.strip_prefix('.') {
        let end = after
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(after.len());
        if end == 0 {
            return None;
        }
        rest = &after[end..];
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ => {
            let sign = match rest.get(..1)? {
                "+" => 1,
                "-" => -1,
                _ => return None,
            };
            let zone = rest[1..].replace(':', "");
            if zone.len() != 4 {
                return None;
            }
            let hours = digits(&zone, 0..2)?;
            let minutes = digits(&zone, 2..4)?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            sign * (hours * 3600 + minutes * 60)
        }
    };
    if !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    // Dia que não existe (31/02) não volta igual.
    if day < 1 || civil_from_days(days) != (year, month, day) {
        return None;
    }
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

/// Segundos Unix em ISO 8601 UTC (`2027-01-05T21:00:00Z`).
pub fn format_time(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let of_day = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

fn digits(text: &str, range: std::ops::Range<usize>) -> Option<i64> {
    let part = text.get(range)?;
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

/// Dias desde 1970-01-01 (algoritmo de Howard Hinnant).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// JPEG mínimo (um segmento APP0 e o cabeçalho do quadro) com a largura e a altura pedidas, para
/// os testes.
#[cfg(test)]
pub(crate) fn test_jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, b'J', b'F'];
    bytes.extend([0xFF, 0xFF, 0xC0, 0x00, 0x11, 0x08]);
    bytes.extend(height.to_be_bytes());
    bytes.extend(width.to_be_bytes());
    bytes.extend([0x03, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    bytes.extend([0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9]);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo(url: &str) -> MediaItem {
        MediaItem {
            url: url.into(),
            video: false,
        }
    }

    fn video(url: &str) -> MediaItem {
        MediaItem {
            url: url.into(),
            video: true,
        }
    }

    #[test]
    fn each_kind_takes_the_right_media() {
        let a = photo("https://x/a.jpg");
        let v = video("https://x/v.mp4");
        assert!(validate(PostKind::Image, std::slice::from_ref(&a), "oi").is_ok());
        assert!(validate(PostKind::Image, std::slice::from_ref(&v), "").is_err());
        assert!(validate(PostKind::Reel, std::slice::from_ref(&v), "oi").is_ok());
        assert!(validate(PostKind::Reel, std::slice::from_ref(&a), "").is_err());
        assert!(validate(PostKind::Story, std::slice::from_ref(&v), "").is_ok());
        assert_eq!(
            validate(PostKind::Story, std::slice::from_ref(&a), "legenda").unwrap_err(),
            "stories não têm legenda"
        );
        assert!(validate(PostKind::Story, &[a.clone(), a.clone()], "").is_err());
        assert!(validate(PostKind::Carousel, &[a.clone(), v.clone()], "oi").is_ok());
        assert!(
            validate(PostKind::Carousel, std::slice::from_ref(&a), "")
                .unwrap_err()
                .contains("de 2 a 10")
        );
        assert!(validate(PostKind::Carousel, &vec![a.clone(); 11], "").is_err());
        assert_eq!(
            validate(PostKind::Image, &[], "").unwrap_err(),
            "informe pelo menos uma mídia"
        );
    }

    #[test]
    fn media_is_a_public_https_url_or_a_full_local_path() {
        let local = std::env::temp_dir().join("a.jpg");
        let local = local.to_string_lossy();
        assert!(validate(PostKind::Image, &[photo(&local)], "").is_ok());
        assert_eq!(photo(&local).local_path(), Some(Path::new(&*local)));
        assert_eq!(photo("https://x/a.jpg").local_path(), None);
        let error = validate(PostKind::Image, &[photo("fotos/a.jpg")], "").unwrap_err();
        assert!(error.contains("caminho completo"), "{error}");
        assert!(validate(PostKind::Image, &[photo("http://x/a.jpg")], "").is_err());
        let long = format!("http://{}", "a".repeat(100));
        assert!(
            validate(PostKind::Image, &[photo(&long)], "")
                .unwrap_err()
                .contains("…)")
        );
    }

    #[test]
    fn caption_limits_follow_instagram() {
        let a = [photo("https://x/a.jpg")];
        let long = "a".repeat(MAX_CAPTION_CHARS + 1);
        assert!(
            validate(PostKind::Image, &a, &long)
                .unwrap_err()
                .contains("2200")
        );
        let tags = (0..31)
            .map(|i| format!("#t{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            validate(PostKind::Image, &a, &tags)
                .unwrap_err()
                .contains("hashtags")
        );
        let mentions = (0..21)
            .map(|i| format!("@p{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            validate(PostKind::Image, &a, &mentions)
                .unwrap_err()
                .contains("menções")
        );
        // `#` solto e e-mail não contam como tag nem menção além do que são.
        assert_eq!(count_tags("# solto e #ok", '#'), 1);
    }

    #[test]
    fn parses_iso_times_with_zone() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2027-01-05T18:00:00-03:00"), Some(1_799_182_800));
        assert_eq!(parse_time("2027-01-05T21:00Z"), Some(1_799_182_800));
        assert_eq!(
            parse_time("2027-01-05 21:00:00.123+0000"),
            Some(1_799_182_800)
        );
        assert_eq!(parse_time("2024-02-29T00:00:00z"), Some(1_709_164_800));
        for bad in [
            "2027-01-05T18:00:00",
            "2027-02-30T10:00Z",
            "2027-13-01T10:00Z",
            "2027-01-05T25:00Z",
            "2027-01-05T10:00:61Z",
            "2027/01/05T10:00Z",
            "2027-01-05X10:00Z",
            "2027-01-05T10-00Z",
            "2027-01-05T10:00.Z",
            "2027-01-05T10:00+3",
            "2027-01-05T10:00+25:00",
            "2027-01-05T10:00*03:00",
            "2027-01-00T10:00Z",
            "abc",
            "",
        ] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
    }

    #[test]
    fn formats_utc_times() {
        assert_eq!(format_time(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_time(1_799_182_800), "2027-01-05T21:00:00Z");
        assert_eq!(format_time(1_709_164_800 + 3661), "2024-02-29T01:01:01Z");
        assert_eq!(format_time(-1), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn post_status_serializes_flat_in_camel_case() {
        let post = Post {
            id: "p1".into(),
            kind: PostKind::Image,
            media: vec![photo("https://x/a.jpg")],
            caption: "oi".into(),
            scheduled_at: 10,
            created_at: 5,
            status: PostStatus::Published {
                media_id: "M".into(),
                permalink: None,
                published_at: 11,
            },
            approval: Approval::default(),
            approval_requested_at: None,
            cover: None,
            cover_error: None,
        };
        let json = serde_json::to_value(&post).unwrap();
        assert_eq!(json["status"], "published");
        assert_eq!(json["mediaId"], "M");
        assert_eq!(json["scheduledAt"], 10);
        assert!(json.get("permalink").is_none());
        assert!(json.get("cover").is_none() && json.get("coverError").is_none());
        let back: Post = serde_json::from_value(json).unwrap();
        assert_eq!(back, post);

        let reel = Post {
            kind: PostKind::Reel,
            cover: Some("/capas/capa.jpg".into()),
            cover_error: Some("túnel fora".into()),
            ..post
        };
        let json = serde_json::to_value(&reel).unwrap();
        assert_eq!(json["cover"], "/capas/capa.jpg");
        assert_eq!(json["coverError"], "túnel fora");
        assert_eq!(serde_json::from_value::<Post>(json).unwrap(), reel);
    }

    #[test]
    fn only_reels_take_a_full_path_jpeg_cover() {
        let jpg = std::env::temp_dir().join("capa.JPG");
        let jpg = jpg.to_string_lossy();
        assert!(validate_cover(PostKind::Reel, None).is_ok());
        assert!(validate_cover(PostKind::Image, None).is_ok());
        assert!(validate_cover(PostKind::Reel, Some(&jpg)).is_ok());
        assert_eq!(
            validate_cover(PostKind::Story, Some(&jpg)).unwrap_err(),
            "só reel tem capa (cover)"
        );
        let relative = validate_cover(PostKind::Reel, Some("capa.jpg")).unwrap_err();
        assert!(relative.contains("caminho completo"), "{relative}");
        let url = validate_cover(PostKind::Reel, Some("https://x/capa.jpg")).unwrap_err();
        assert!(url.contains("caminho completo"), "{url}");
        let png = std::env::temp_dir().join("capa.png");
        let png = validate_cover(PostKind::Reel, Some(&png.to_string_lossy())).unwrap_err();
        assert!(png.contains(".jpg"), "{png}");
    }

    #[test]
    fn reads_jpeg_size_from_the_frame_header() {
        assert_eq!(jpeg_size(&test_jpeg(1080, 1920)), Some((1080, 1920)));
        assert_eq!(jpeg_size(&test_jpeg(1920, 1080)), Some((1920, 1080)));
        assert_eq!(jpeg_size(b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(jpeg_size(&[0xFF, 0xD8, 0xFF, 0xDA, 0, 2]), None);
        assert_eq!(jpeg_size(&test_jpeg(1080, 1920)[..10]), None);
        assert_eq!(jpeg_size(&[]), None);
    }
}
