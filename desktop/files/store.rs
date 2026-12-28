//! Keep WebView2 downloads (including the Windows zone marker) on the same volume.
//! Only expose a final name once validation and the no-overwrite rename succeed.
use std::{
    fs,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use url::Url;
use windows::{Win32::Storage::FileSystem::MoveFileW, core::HSTRING};

pub const INVALID_PDF: &str =
    "服务器返回的不是有效 PDF，可能是登录或权限提示。请回到网站确认登录后重试。";
pub const WRITE_ERROR: &str = "无法保存文件，请检查下载文件夹权限或磁盘空间。";
pub const INVALID_DOCUMENT: &str =
    "下载内容与文档格式不符，可能是登录或权限提示。请确认来源后再试。";

pub fn is_pdf(mime: &str, url: &str) -> bool {
    let kind = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    matches!(kind.as_str(), "application/pdf" | "application/x-pdf")
        || kind == "application/octet-stream" && pdf_path(url)
}

pub fn pdf_path(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| u.path().to_ascii_lowercase().ends_with(".pdf"))
}

fn safe_name(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default().replace(
        |ch: char| {
            ch.is_control()
                || "<>:\"|?*".contains(ch)
                || matches!(ch,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        },
        "_",
    );
    let name = name.trim_matches([' ', '.']);
    if name.is_empty() {
        return "下载文件".into();
    }
    let mut name = name.to_owned();
    let first = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if matches!(
        first.as_str(),
        "CON" | "AUX" | "PRN" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        first
            .strip_prefix(prefix)
            .is_some_and(|s| s.chars().count() == 1 && "0123456789¹²³".contains(s))
    }) {
        name.insert(0, '_');
    }
    // Never truncate the extension into another file type.
    if name.encode_utf16().count() > 150 {
        let (stem, ext) = name
            .rsplit_once('.')
            .filter(|(_, s)| s.encode_utf16().count() <= 24)
            .map(|(s, e)| (s, format!(".{e}")))
            .unwrap_or((&name, ".bin".into()));
        name = format!("{}{ext}", stem.chars().take(62).collect::<String>());
    }
    name
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Pdf,
    Document,
    Other,
}
#[derive(Debug)]
pub struct Saved {
    pub path: PathBuf,
    pub kind: Kind,
}

pub struct Stage {
    directory: TempDir,
    pub path: PathBuf,
    kind: Kind,
}
impl Stage {
    pub fn new(root: &Path, name: &str, pdf: bool) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        let mut name = safe_name(name);
        let ext = Path::new(&name)
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        if pdf && ext != "pdf" {
            name.push_str(".pdf");
        }
        let kind = match ext.as_str() {
            "pdf" => Kind::Pdf,
            _ if pdf => Kind::Pdf,
            "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "rtf" | "txt" | "csv" | "odt"
            | "ods" | "odp" => Kind::Document,
            _ => Kind::Other,
        };
        let directory = tempfile::Builder::new().prefix(".sa-").tempdir_in(root)?;
        Ok(Self {
            path: directory.path().join(name),
            directory,
            kind,
        })
    }
    pub fn finish(self) -> Result<Saved, &'static str> {
        let extension = self
            .path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        if self.kind == Kind::Pdf {
            let mut file = fs::File::open(&self.path).map_err(|_| WRITE_ERROR)?;
            let mut head = [0; 1024];
            let n = file.read(&mut head).map_err(|_| WRITE_ERROR)?;
            let bytes = head[..n]
                .strip_prefix(b"\xef\xbb\xbf")
                .unwrap_or(&head[..n]);
            let size = file.metadata().map_err(|_| WRITE_ERROR)?.len();
            let mut tail = [0; 2048];
            let n = size.min(tail.len() as u64) as usize;
            file.seek(SeekFrom::End(-(n as i64)))
                .and_then(|_| file.read_exact(&mut tail[..n]))
                .map_err(|_| WRITE_ERROR)?;
            // A login response and a truncated stream with a valid header
            // must never be handed to a viewer as complete PDF documents.
            if !bytes.trim_ascii_start().starts_with(b"%PDF-")
                || !tail[..n].windows(5).any(|w| w == b"%%EOF")
            {
                return Err(INVALID_PDF);
            }
        } else if matches!(
            extension.as_str(),
            "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp"
        ) {
            let mut prefix = [0; 8];
            let mut file = fs::File::open(&self.path).map_err(|_| WRITE_ERROR)?;
            // OOXML/ODF are ZIP packages. Encrypted Office documents may
            // instead be a compound file. This is a type check, not a parser.
            if file.read_exact(&mut prefix).is_err()
                || !(prefix.starts_with(b"PK\x03\x04")
                    || prefix == [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1])
            {
                return Err(INVALID_DOCUMENT);
            }
        }
        let root = self.directory.path().parent().ok_or(WRITE_ERROR)?;
        let stem = self.path.file_stem().unwrap_or_default().to_string_lossy();
        let ext = self
            .path
            .extension()
            .map(|s| format!(".{}", s.to_string_lossy()))
            .unwrap_or_default();
        let source = HSTRING::from(self.path.as_os_str());
        for i in 0..10000 {
            let suffix = if i == 0 {
                String::new()
            } else {
                format!(" ({i})")
            };
            let path = root.join(format!("{stem}{suffix}{ext}"));
            // std::fs::rename replaces existing files on Windows.
            match unsafe { MoveFileW(&source, &HSTRING::from(path.as_os_str())) } {
                Ok(()) => {
                    return Ok(Saved {
                        path,
                        kind: self.kind,
                    });
                }
                Err(e)
                    if [
                        windows::Win32::Foundation::ERROR_FILE_EXISTS,
                        windows::Win32::Foundation::ERROR_ALREADY_EXISTS,
                    ]
                    .iter()
                    .any(|code| e.code() == code.to_hresult()) =>
                {
                    continue;
                }
                Err(_) => return Err(WRITE_ERROR),
            }
        }
        Err("同名文件过多，请先整理下载文件夹。")
    }
}

pub fn edge_target(path: &Path) -> Option<Url> {
    let url = Url::from_file_path(path).ok()?;
    (url.host().is_none() && path.extension()?.eq_ignore_ascii_case("pdf")).then_some(url)
}
