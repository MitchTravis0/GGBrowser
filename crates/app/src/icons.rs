//! Small pictures, drawn as lines so that they are sharp in any size and colour.

use eframe::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Folder,
    NewFolder,
    Document,
    Picture,
    Video,
    Sound,
    Code,
    Archive,
    Program,
    File,
    Drive,
    Home,
    Plus,
    Minus,
    Moon,
    Sun,
    Back,
    Forward,
    Up,
    Next,
    Close,
    Grid,
    List,
    Split,
    Panel,
    Bin,
    More,
    Search,
    Space,
    Help,
}

/// By the end of the name, because looking into the file would take the drive.
pub fn of_file(name: &str) -> Icon {
    let Some((_, end)) = name.rsplit_once('.') else { return Icon::File };
    let end = end.to_ascii_lowercase();
    KINDS.iter().find(|(_, ends)| ends.contains(&&*end)).map_or(Icon::File, |(icon, _)| *icon)
}

/// The ends that belong to a kind of file.
pub fn ends(icon: Icon) -> &'static [&'static str] {
    KINDS.iter().find(|(kind, _)| *kind == icon).map_or(&[], |(_, ends)| ends)
}

/// What people call it.
pub fn kind(icon: Icon) -> &'static str {
    match icon {
        Icon::Folder => "Folder",
        Icon::Document => "Document",
        Icon::Picture => "Picture",
        Icon::Video => "Video",
        Icon::Sound => "Sound",
        Icon::Code => "Code or data",
        Icon::Archive => "Archive",
        Icon::Program => "Program",
        Icon::Drive => "Drive",
        _ => "File",
    }
}

const KINDS: &[(Icon, &[&str])] = &[
    (
        Icon::Document,
        &["pdf", "doc", "docx", "odt", "rtf", "txt", "md", "xls", "xlsx", "ods", "csv", "ppt", "pptx", "odp", "epub"],
    ),
    (
        Icon::Picture,
        &["jpg", "jpeg", "png", "gif", "bmp", "webp", "svg", "ico", "tif", "tiff", "heic", "avif", "psd", "raw"],
    ),
    (Icon::Video, &["mp4", "mkv", "mov", "avi", "webm", "wmv", "m4v"]),
    (Icon::Sound, &["mp3", "wav", "flac", "ogg", "opus", "m4a", "aac", "wma"]),
    (
        Icon::Code,
        &[
            "rs", "c", "h", "cpp", "hpp", "cs", "go", "java", "js", "ts", "jsx", "tsx", "py", "rb", "php", "lua", "sh",
            "ps1", "bat", "cmd", "html", "htm", "css", "json", "xml", "toml", "yaml", "yml", "sql", "ini",
        ],
    ),
    (Icon::Archive, &["zip", "7z", "rar", "tar", "gz", "xz", "bz2", "zst", "iso", "cab"]),
    (Icon::Program, &["exe", "msi", "appimage", "deb", "rpm", "com", "scr"]),
];

type Line = &'static [(f32, f32)];

const PAGE: Line = &[(6.0, 3.0), (14.0, 3.0), (18.0, 7.0), (18.0, 21.0), (6.0, 21.0), (6.0, 3.0)];
const FOLD: Line = &[(14.0, 3.0), (14.0, 7.0), (18.0, 7.0)];
const FRAME: Line = &[(4.0, 5.0), (20.0, 5.0), (20.0, 19.0), (4.0, 19.0), (4.0, 5.0)];
const FOLDER: Line = &[
    (3.0, 7.0),
    (3.6, 5.6),
    (5.0, 5.0),
    (9.0, 5.0),
    (11.0, 7.5),
    (19.0, 7.5),
    (20.4, 8.1),
    (21.0, 9.5),
    (21.0, 17.0),
    (20.4, 18.4),
    (19.0, 19.0),
    (5.0, 19.0),
    (3.6, 18.4),
    (3.0, 17.0),
    (3.0, 7.0),
];

/// In a square of 24 by 24: lines, and circles with their middle and radius.
fn lines(icon: Icon) -> (&'static [Line], &'static [(f32, f32, f32)]) {
    match icon {
        Icon::Folder => (&[FOLDER], &[]),
        Icon::NewFolder => (&[FOLDER, &[(9.0, 13.2), (15.0, 13.2)], &[(12.0, 10.2), (12.0, 16.2)]], &[]),
        Icon::Document => (&[PAGE, FOLD, &[(9.0, 12.0), (15.0, 12.0)], &[(9.0, 16.0), (15.0, 16.0)]], &[]),
        Icon::File => (&[PAGE, FOLD], &[]),
        Icon::Picture => (
            &[FRAME, &[(4.0, 16.0), (9.0, 11.0), (13.0, 15.0)], &[(12.0, 14.0), (15.0, 12.0), (20.0, 17.0)]],
            &[(15.5, 9.0, 1.0)],
        ),
        Icon::Video => (&[FRAME, &[(10.0, 9.0), (15.0, 12.0), (10.0, 15.0), (10.0, 9.0)]], &[]),
        Icon::Sound => {
            (&[&[(9.0, 17.5), (9.0, 6.0), (19.0, 4.0), (19.0, 15.5)]], &[(6.5, 17.5, 2.5), (16.5, 15.5, 2.5)])
        }
        Icon::Code => (
            &[
                &[(8.0, 8.0), (4.0, 12.0), (8.0, 16.0)],
                &[(16.0, 8.0), (20.0, 12.0), (16.0, 16.0)],
                &[(13.5, 5.5), (10.5, 18.5)],
            ],
            &[],
        ),
        Icon::Archive => (
            &[
                &[(5.0, 3.0), (19.0, 3.0), (19.0, 21.0), (5.0, 21.0), (5.0, 3.0)],
                &[(12.0, 3.0), (12.0, 5.5)],
                &[(12.0, 8.0), (12.0, 10.5)],
                &[(10.5, 13.0), (13.5, 13.0), (13.5, 17.0), (10.5, 17.0), (10.5, 13.0)],
            ],
            &[],
        ),
        Icon::Program => (&[FRAME, &[(4.0, 9.0), (20.0, 9.0)]], &[]),
        Icon::Drive => (
            &[&[(4.0, 7.0), (20.0, 7.0), (20.0, 17.0), (4.0, 17.0), (4.0, 7.0)], &[(7.0, 13.5), (12.0, 13.5)]],
            &[(16.5, 13.5, 0.8)],
        ),
        Icon::Home => (
            &[&[
                (4.0, 11.0),
                (12.0, 4.0),
                (20.0, 11.0),
                (20.0, 20.0),
                (15.0, 20.0),
                (15.0, 14.0),
                (9.0, 14.0),
                (9.0, 20.0),
                (4.0, 20.0),
                (4.0, 11.0),
            ]],
            &[],
        ),
        Icon::Plus => (&[&[(12.0, 6.0), (12.0, 18.0)], &[(6.0, 12.0), (18.0, 12.0)]], &[]),
        Icon::Minus => (&[&[(6.0, 12.0), (18.0, 12.0)]], &[]),
        Icon::Moon => (
            &[&[
                (20.0, 14.5),
                (17.0, 15.2),
                (13.4, 14.4),
                (10.6, 12.2),
                (9.2, 9.0),
                (9.1, 6.0),
                (9.5, 4.0),
                (6.0, 6.0),
                (3.9, 9.4),
                (3.7, 13.2),
                (5.2, 16.8),
                (8.2, 19.4),
                (12.0, 20.3),
                (15.7, 19.5),
                (18.4, 17.4),
                (20.0, 14.5),
            ]],
            &[],
        ),
        Icon::Sun => (
            &[
                &[(12.0, 2.5), (12.0, 5.0)],
                &[(12.0, 19.0), (12.0, 21.5)],
                &[(2.5, 12.0), (5.0, 12.0)],
                &[(19.0, 12.0), (21.5, 12.0)],
                &[(5.3, 5.3), (7.0, 7.0)],
                &[(17.0, 17.0), (18.7, 18.7)],
                &[(5.3, 18.7), (7.0, 17.0)],
                &[(17.0, 7.0), (18.7, 5.3)],
            ],
            &[(12.0, 12.0, 4.0)],
        ),
        Icon::Back => (&[&[(15.0, 5.0), (8.0, 12.0), (15.0, 19.0)]], &[]),
        Icon::Forward => (&[&[(9.0, 5.0), (16.0, 12.0), (9.0, 19.0)]], &[]),
        Icon::Up => (&[&[(12.0, 19.0), (12.0, 5.5)], &[(6.0, 11.0), (12.0, 5.0), (18.0, 11.0)]], &[]),
        Icon::Next => (&[&[(10.0, 7.5), (14.5, 12.0), (10.0, 16.5)]], &[]),
        Icon::Grid => (
            &[
                &[(4.0, 4.0), (10.0, 4.0), (10.0, 10.0), (4.0, 10.0), (4.0, 4.0)],
                &[(14.0, 4.0), (20.0, 4.0), (20.0, 10.0), (14.0, 10.0), (14.0, 4.0)],
                &[(4.0, 14.0), (10.0, 14.0), (10.0, 20.0), (4.0, 20.0), (4.0, 14.0)],
                &[(14.0, 14.0), (20.0, 14.0), (20.0, 20.0), (14.0, 20.0), (14.0, 14.0)],
            ],
            &[],
        ),
        Icon::List => (&[&[(4.0, 6.0), (20.0, 6.0)], &[(4.0, 12.0), (20.0, 12.0)], &[(4.0, 18.0), (20.0, 18.0)]], &[]),
        Icon::Split => (&[FRAME, &[(12.0, 5.0), (12.0, 19.0)]], &[]),
        Icon::Panel => (&[FRAME, &[(15.0, 5.0), (15.0, 19.0)]], &[]),
        Icon::Space => (&[FRAME, &[(13.0, 5.0), (13.0, 19.0)], &[(13.0, 13.0), (20.0, 13.0)]], &[]),
        Icon::Help => (
            &[
                &[
                    (9.2, 9.6),
                    (9.7, 8.1),
                    (11.0, 7.2),
                    (12.6, 7.2),
                    (14.0, 8.0),
                    (14.6, 9.5),
                    (14.2, 11.0),
                    (12.0, 12.8),
                    (12.0, 14.0),
                ],
                &[(12.0, 16.6), (12.0, 17.0)],
            ],
            &[(12.0, 12.0, 9.0)],
        ),
        Icon::Search => (&[&[(15.5, 15.5), (20.0, 20.0)]], &[(11.0, 11.0, 6.5)]),
        Icon::More => (&[&[(4.0, 8.0), (20.0, 8.0)], &[(4.0, 16.0), (14.0, 16.0)], &[(18.0, 14.0), (18.0, 18.0)]], &[]),
        Icon::Bin => (
            &[
                &[(5.0, 7.0), (19.0, 7.0)],
                &[(10.0, 7.0), (10.0, 4.0), (14.0, 4.0), (14.0, 7.0)],
                &[(7.0, 7.0), (8.0, 20.0), (16.0, 20.0), (17.0, 7.0)],
            ],
            &[],
        ),
        Icon::Close => (&[&[(7.0, 7.0), (17.0, 17.0)], &[(17.0, 7.0), (7.0, 17.0)]], &[]),
    }
}

pub fn draw(painter: &Painter, middle: Pos2, size: f32, icon: Icon, color: Color32, inside: Color32) {
    let scale = size / 24.0;
    let corner = middle - vec2(size, size) / 2.0;
    let at = |(x, y): (f32, f32)| corner + vec2(x, y) * scale;
    let stroke = Stroke::new((1.7 * scale).clamp(1.2, 2.4), color);
    if icon == Icon::Folder {
        // The whole shape isn't convex, and only such ones can be filled.
        painter.rect_filled(Rect::from_min_max(at((3.0, 7.5)), at((21.0, 19.0))), 2.0 * scale, inside);
        let tab = [(3.0, 9.5), (3.0, 7.0), (3.6, 5.6), (5.0, 5.0), (9.0, 5.0), (11.0, 7.5), (11.0, 9.5)];
        painter.add(Shape::convex_polygon(tab.map(at).to_vec(), inside, Stroke::NONE));
    }
    let (lines, circles) = lines(icon);
    for line in lines {
        let mut points: Vec<_> = line.iter().copied().map(at).collect();
        if line.len() > 2 && line.first() == line.last() {
            points.pop();
            painter.add(Shape::closed_line(points, stroke));
        } else {
            painter.add(Shape::line(points, stroke));
        }
    }
    for &(x, y, radius) in circles {
        painter.circle_stroke(at((x, y)), radius * scale, stroke);
    }
}

/// Where the icon of a row goes, and where its text begins.
pub fn beside(row: Rect, left: f32) -> (Pos2, f32) {
    (pos2(left + 10.0, row.center().y), left + 31.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        for (name, icon) in [
            ("a.JPG", Icon::Picture),
            ("a.tar.gz", Icon::Archive),
            ("read.me.txt", Icon::Document),
            (".gitignore", Icon::File),
            ("Makefile", Icon::File),
            ("ä.", Icon::File),
        ] {
            assert_eq!(of_file(name), icon, "{name}");
        }
    }
}
