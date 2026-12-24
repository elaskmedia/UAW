use crate::security::StorageRoot;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const MAX_DOCUMENT_BYTES: u64 = 25_000_000;

#[derive(Debug, Clone, Serialize)]
pub struct DocumentInfo {
    pub path: String,
    pub format: String,
    pub bytes: u64,
    pub modified_at_unix_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocumentContent {
    pub path: String,
    pub format: String,
    pub text: String,
    pub metadata: Value,
    pub revision: String,
    pub modified_at_unix_ms: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveDocumentInput {
    pub path: String,
    pub title: String,
    pub content: String,
    pub sheets: Option<Vec<Vec<Vec<String>>>>,
    /// SHA-256 of the bytes that were opened. It prevents silently replacing a
    /// document that another operation changed after it was loaded.
    pub expected_revision: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocumentHistoryEntry {
    pub revision: String,
    pub bytes: u64,
    pub created_at_unix_ms: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RestoreDocumentInput {
    pub path: String,
    pub revision: String,
    pub expected_revision: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateDocumentInput {
    pub path: String,
    pub title: String,
    pub content: String,
    /// Tab-separated rows for spreadsheet formats; lines for presentation slides.
    pub sheets: Option<Vec<Vec<Vec<String>>>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ConvertDocumentInput {
    pub source: String,
    pub destination: String,
    #[serde(default)]
    pub overwrite: bool,
}

pub struct DocumentService {
    root: StorageRoot,
}

impl DocumentService {
    pub fn open(storage_root: &Path) -> Result<Self, String> {
        let root = StorageRoot::create(storage_root).map_err(|error| error.to_string())?;
        root.create_dir_all(Path::new("documents"))
            .map_err(|error| format!("create documents root: {error}"))?;
        let service = Self { root };
        service.recover_interrupted_writes()?;
        Ok(service)
    }

    pub fn list(&self) -> Result<Vec<DocumentInfo>, String> {
        let directory = self
            .root
            .resolve_for_read(Path::new("documents"))
            .map_err(|error| error.to_string())?;
        let mut result = Vec::new();
        let mut pending = vec![directory];
        while let Some(current) = pending.pop() {
            if result.len() >= 1000 {
                break;
            }
            for entry in fs::read_dir(&current).map_err(|error| error.to_string())? {
                let entry = entry.map_err(|error| error.to_string())?;
                let entry_name = entry.file_name().to_string_lossy().to_string();
                if entry_name.starts_with('.') {
                    continue;
                }
                let metadata =
                    fs::symlink_metadata(entry.path()).map_err(|error| error.to_string())?;
                if is_reparse(&metadata) {
                    continue;
                }
                if metadata.is_dir() {
                    pending.push(entry.path());
                    continue;
                }
                let extension = entry
                    .path()
                    .extension()
                    .and_then(|value| value.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if DocumentFormat::from_extension(&extension).is_none() {
                    continue;
                }
                let entry_path = entry.path();
                let relative = entry_path
                    .strip_prefix(self.documents_root()?)
                    .map_err(|error| error.to_string())?;
                result.push(DocumentInfo {
                    path: slash_path(relative),
                    format: extension,
                    bytes: metadata.len(),
                    modified_at_unix_ms: modified_ms(&metadata),
                });
            }
        }
        result.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(result)
    }

    pub fn create(&self, input: CreateDocumentInput) -> Result<DocumentContent, String> {
        let relative = safe_relative(&input.path)?;
        let format = DocumentFormat::from_path(&relative)
            .ok_or_else(|| "unsupported document extension".to_owned())?;
        let bytes = build_document_bytes(
            format,
            &input.title,
            &input.content,
            input.sheets.as_deref(),
        )?;
        verify_built_document(format, &bytes)?;
        self.write_atomic(&relative, &bytes, true)?;
        self.read(&slash_path(&relative))
    }

    /// Saves an edited document. Existing files require the revision returned
    /// by read(); this turns a concurrent change into a visible conflict rather
    /// than silently discarding either version.
    pub fn save(&self, input: SaveDocumentInput) -> Result<DocumentContent, String> {
        let relative = safe_relative(&input.path)?;
        let format = DocumentFormat::from_path(&relative)
            .ok_or_else(|| "unsupported document extension".to_owned())?;
        let safe = self
            .root
            .resolve_for_read(&document_relative(&relative))
            .ok()
            .filter(|path| path.is_file());
        if let Some(path) = &safe {
            let current = fs::read(path).map_err(|error| error.to_string())?;
            let current_revision = sha256_hex(&current);
            match input.expected_revision.as_deref() {
                Some(expected) if expected == current_revision => {}
                Some(_) => {
                    return Err("Документ изменился после открытия. Откройте его заново, чтобы не потерять чужие правки.".to_owned())
                }
                None => {
                    return Err("Для изменения существующего документа нужна его текущая ревизия.".to_owned())
                }
            }
        } else if input.expected_revision.is_some() {
            return Err("Документ был удалён после открытия.".to_owned());
        }
        let bytes = build_document_bytes(
            format,
            &input.title,
            &input.content,
            input.sheets.as_deref(),
        )?;
        verify_built_document(format, &bytes)?;
        self.write_atomic(&relative, &bytes, true)?;
        self.read(&slash_path(&relative))
    }

    pub fn read(&self, path: &str) -> Result<DocumentContent, String> {
        let relative = safe_relative(path)?;
        let format = DocumentFormat::from_path(&relative)
            .ok_or_else(|| "unsupported document extension".to_owned())?;
        let safe = self
            .root
            .resolve_for_read(&document_relative(&relative))
            .map_err(|error| format!("unsafe document path: {error}"))?;
        let metadata = fs::metadata(&safe).map_err(|error| error.to_string())?;
        if !metadata.is_file() || metadata.len() > MAX_DOCUMENT_BYTES {
            return Err("document is not a regular file under 25 MB".to_owned());
        }
        let bytes = fs::read(&safe).map_err(|error| error.to_string())?;
        let (text, details) = extract(format, &bytes)?;
        Ok(DocumentContent {
            path: slash_path(&relative),
            format: format.name().to_owned(),
            text,
            metadata: json!({"bytes": metadata.len(), "details": details, "format": format.name()}),
            revision: sha256_hex(&bytes),
            modified_at_unix_ms: modified_ms(&metadata),
        })
    }

    pub fn convert(&self, input: ConvertDocumentInput) -> Result<DocumentContent, String> {
        let source = self.read(&input.source)?;
        let destination = safe_relative(&input.destination)?;
        let format = DocumentFormat::from_path(&destination)
            .ok_or_else(|| "unsupported destination extension".to_owned())?;
        if format == DocumentFormat::Pdf && source.format != "txt" && source.format != "md" {
            return Err("PDF export currently accepts txt or md sources".to_owned());
        }
        let title = destination
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("UAW document");
        if self
            .root
            .resolve_for_read(&document_relative(&destination))
            .is_ok_and(|path| path.exists())
            && !input.overwrite
        {
            return Err(
                "Файл назначения уже существует. Выберите другое имя или разрешите замену."
                    .to_owned(),
            );
        }
        self.create(CreateDocumentInput {
            path: slash_path(&destination),
            title: title.to_owned(),
            content: source.text,
            sheets: None,
        })
    }

    pub fn history(&self, path: &str) -> Result<Vec<DocumentHistoryEntry>, String> {
        let relative = safe_relative(path)?;
        let directory = self.documents_root()?.join(".history").join(&relative);
        if !directory.is_dir() {
            return Ok(vec![]);
        }
        let mut entries = Vec::new();
        for entry in fs::read_dir(directory).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let metadata = fs::symlink_metadata(entry.path()).map_err(|error| error.to_string())?;
            if !metadata.is_file() || is_reparse(&metadata) {
                continue;
            }
            let bytes = fs::read(entry.path()).map_err(|error| error.to_string())?;
            entries.push(DocumentHistoryEntry {
                revision: sha256_hex(&bytes),
                bytes: metadata.len(),
                created_at_unix_ms: modified_ms(&metadata),
            });
        }
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.created_at_unix_ms));
        Ok(entries)
    }

    pub fn restore(&self, input: RestoreDocumentInput) -> Result<DocumentContent, String> {
        let relative = safe_relative(&input.path)?;
        let format = DocumentFormat::from_path(&relative)
            .ok_or_else(|| "unsupported document extension".to_owned())?;
        let current = self.read(&slash_path(&relative))?;
        if input.expected_revision.as_deref() != Some(current.revision.as_str()) {
            return Err(
                "Документ изменился после открытия. Обновите его перед восстановлением версии."
                    .to_owned(),
            );
        }
        let directory = self.documents_root()?.join(".history").join(&relative);
        let bytes = fs::read_dir(&directory)
            .map_err(|error| format!("История документа недоступна: {error}"))?
            .filter_map(Result::ok)
            .find_map(|entry| {
                let bytes = fs::read(entry.path()).ok()?;
                (sha256_hex(&bytes) == input.revision).then_some(bytes)
            })
            .ok_or_else(|| "Выбранная версия документа не найдена.".to_owned())?;
        verify_built_document(format, &bytes)?;
        self.write_atomic(&relative, &bytes, true)?;
        self.read(&slash_path(&relative))
    }

    pub fn delete(&self, path: &str) -> Result<(), String> {
        let relative = safe_relative(path)?;
        let safe = self
            .root
            .resolve_for_write(&document_relative(&relative))
            .map_err(|error| format!("unsafe document path: {error}"))?;
        let metadata = fs::symlink_metadata(&safe).map_err(|error| error.to_string())?;
        if !metadata.is_file() || is_reparse(&metadata) {
            return Err("Удалить можно только обычный документ.".to_owned());
        }
        let trash = self
            .documents_root()?
            .join(".trash")
            .join(now_ms().to_string())
            .join(&relative);
        if let Some(parent) = trash.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        fs::rename(&safe, &trash).map_err(|error| error.to_string())
    }

    fn documents_root(&self) -> Result<PathBuf, String> {
        self.root
            .resolve_for_read(Path::new("documents"))
            .map_err(|error| error.to_string())
    }

    fn write_atomic(
        &self,
        relative: &Path,
        bytes: &[u8],
        keep_history: bool,
    ) -> Result<(), String> {
        let safe = self
            .root
            .resolve_for_write(&document_relative(relative))
            .map_err(|error| format!("unsafe document path: {error}"))?;
        if let Some(parent) = safe.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let name = safe
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| "document file name is not valid UTF-8".to_owned())?;
        let parent = safe
            .parent()
            .ok_or_else(|| "document has no parent directory".to_owned())?;
        let backup = parent.join(format!(".{name}.uaw-old"));
        if backup.exists() {
            if safe.exists() {
                let _ = fs::remove_file(&backup);
            } else {
                fs::rename(&backup, &safe).map_err(|error| error.to_string())?;
            }
        }
        if keep_history && safe.exists() {
            let previous = fs::read(&safe).map_err(|error| error.to_string())?;
            self.archive_version(relative, &previous)?;
        }
        let temporary = parent.join(format!(
            ".{name}.uaw-tmp-{}-{}",
            std::process::id(),
            now_ms()
        ));
        {
            let mut file = fs::File::create(&temporary).map_err(|error| error.to_string())?;
            file.write_all(bytes).map_err(|error| error.to_string())?;
            file.sync_all().map_err(|error| error.to_string())?;
        }
        if safe.exists() {
            fs::rename(&safe, &backup).map_err(|error| error.to_string())?;
            if let Err(error) = fs::rename(&temporary, &safe) {
                let _ = fs::rename(&backup, &safe);
                let _ = fs::remove_file(&temporary);
                return Err(error.to_string());
            }
            let _ = fs::remove_file(backup);
        } else if let Err(error) = fs::rename(&temporary, &safe) {
            let _ = fs::remove_file(&temporary);
            return Err(error.to_string());
        }
        Ok(())
    }

    fn archive_version(&self, relative: &Path, bytes: &[u8]) -> Result<(), String> {
        let directory = self.documents_root()?.join(".history").join(relative);
        fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        let name = relative
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("document");
        let revision = sha256_hex(bytes);
        let mut target = directory.join(format!("{:020}-{}-{}", now_ms(), &revision[..12], name));
        let mut suffix = 1u32;
        while target.exists() {
            target = directory.join(format!(
                "{:020}-{}-{}-{}",
                now_ms(),
                &revision[..12],
                suffix,
                name
            ));
            suffix += 1;
        }
        fs::write(&target, bytes).map_err(|error| error.to_string())?;
        let mut versions = fs::read_dir(&directory)
            .map_err(|error| error.to_string())?
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let metadata = entry.metadata().ok()?;
                metadata
                    .is_file()
                    .then_some((entry.path(), modified_ms(&metadata)))
            })
            .collect::<Vec<_>>();
        versions.sort_by_key(|version| std::cmp::Reverse(version.1));
        for (path, _) in versions.into_iter().skip(10) {
            let _ = fs::remove_file(path);
        }
        Ok(())
    }

    fn recover_interrupted_writes(&self) -> Result<(), String> {
        let mut pending = vec![self.documents_root()?];
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(&directory).map_err(|error| error.to_string())? {
                let entry = entry.map_err(|error| error.to_string())?;
                let name = entry.file_name().to_string_lossy().to_string();
                if entry.path().is_dir() {
                    if name != ".history" && name != ".trash" {
                        pending.push(entry.path());
                    }
                    continue;
                }
                if let Some(original) = name
                    .strip_prefix('.')
                    .and_then(|value| value.strip_suffix(".uaw-old"))
                {
                    let target = directory.join(original);
                    if target.exists() {
                        let _ = fs::remove_file(entry.path());
                    } else {
                        fs::rename(entry.path(), target).map_err(|error| error.to_string())?;
                    }
                } else if name.starts_with('.') && name.contains(".uaw-tmp-") {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DocumentFormat {
    Docx,
    Pdf,
    Txt,
    Markdown,
    Odt,
    Xlsx,
    Csv,
    Ods,
    Pptx,
    Odp,
}

impl DocumentFormat {
    fn from_path(path: &Path) -> Option<Self> {
        Self::from_extension(&path.extension()?.to_string_lossy().to_ascii_lowercase())
    }
    fn from_extension(value: &str) -> Option<Self> {
        Some(match value {
            "docx" => Self::Docx,
            "pdf" => Self::Pdf,
            "txt" => Self::Txt,
            "md" | "markdown" => Self::Markdown,
            "odt" => Self::Odt,
            "xlsx" => Self::Xlsx,
            "csv" => Self::Csv,
            "ods" => Self::Ods,
            "pptx" => Self::Pptx,
            "odp" => Self::Odp,
            _ => return None,
        })
    }
    fn name(self) -> &'static str {
        match self {
            Self::Docx => "docx",
            Self::Pdf => "pdf",
            Self::Txt => "txt",
            Self::Markdown => "md",
            Self::Odt => "odt",
            Self::Xlsx => "xlsx",
            Self::Csv => "csv",
            Self::Ods => "ods",
            Self::Pptx => "pptx",
            Self::Odp => "odp",
        }
    }
}

fn extract(format: DocumentFormat, bytes: &[u8]) -> Result<(String, Value), String> {
    match format {
        DocumentFormat::Txt | DocumentFormat::Markdown => Ok((
            String::from_utf8(bytes.to_vec()).map_err(|error| error.to_string())?,
            json!({}),
        )),
        DocumentFormat::Csv => {
            let text = String::from_utf8(bytes.to_vec()).map_err(|error| error.to_string())?;
            let rows: Vec<Vec<String>> = text.lines().map(parse_csv_line).collect();
            Ok((
                rows.iter()
                    .map(|row| row.join("\t"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                json!({"rows": rows.len()}),
            ))
        }
        DocumentFormat::Pdf => {
            let text = extract_pdf_text(bytes)?;
            Ok((
                text,
                json!({"pages": bytes.windows(6).filter(|part| *part == b"/Type>").count()}),
            ))
        }
        _ => {
            let xml = read_zip_entry(bytes, primary_xml_name(format))?;
            let (text, details) = extract_xml_text(format, &xml)?;
            Ok((text, details))
        }
    }
}

fn primary_xml_name(format: DocumentFormat) -> &'static str {
    match format {
        DocumentFormat::Docx => "word/document.xml",
        DocumentFormat::Odt | DocumentFormat::Ods | DocumentFormat::Odp => "content.xml",
        DocumentFormat::Xlsx => "xl/worksheets/sheet1.xml",
        DocumentFormat::Pptx => "ppt/slides/slide1.xml",
        _ => "",
    }
}

fn extract_xml_text(format: DocumentFormat, xml: &str) -> Result<(String, Value), String> {
    let wanted: &[&str] = match format {
        DocumentFormat::Docx => &["w:t"],
        DocumentFormat::Xlsx => &["t", "v"],
        DocumentFormat::Pptx => &["a:t"],
        DocumentFormat::Odt | DocumentFormat::Ods | DocumentFormat::Odp => {
            &["text:p", "text:span", "text:p"]
        }
        _ => &[],
    };
    let mut output = String::new();
    let mut cursor = 0usize;
    while let Some((_start, end, tag)) = next_tag(xml, cursor) {
        cursor = end;
        if let Some(name) = tag_name(&tag, false) {
            if wanted.contains(&name) {
                let close = format!("</{name}");
                if let Some(stop) = xml[cursor..].find(&close) {
                    let raw = &xml[cursor..cursor + stop];
                    if !raw.contains('<') {
                        output.push_str(&xml_unescape(strip_tags(raw)));
                    }
                }
            }
        }
        if tag.starts_with("</") && (tag.contains(":p") || tag == "</p>") && !output.ends_with('\n')
        {
            output.push('\n');
        }
    }
    let text = output
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Ok((text, json!({"xml_bytes": xml.len()})))
}

fn next_tag(xml: &str, from: usize) -> Option<(usize, usize, String)> {
    let start = xml[from..].find('<')? + from;
    let end = xml[start..].find('>')? + start + 1;
    Some((start, end, xml[start..end].to_owned()))
}

fn tag_name(tag: &str, closing: bool) -> Option<&str> {
    let body = tag
        .strip_prefix(if closing { "</" } else { "<" })
        .or_else(|| tag.strip_prefix('<'))?;
    body.split(|character: char| character.is_whitespace() || character == '>' || character == '/')
        .next()
}

fn strip_tags(value: &str) -> &str {
    value
}

fn xml_unescape(value: &str) -> String {
    value
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn build_docx(title: &str, content: &str) -> Result<Vec<u8>, String> {
    let paragraphs = content
        .split('\n')
        .map(|line| {
            format!(
                "<w:p><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                xml_escape(line)
            )
        })
        .collect::<Vec<_>>()
        .join("");
    let document = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>{}</w:t></w:r></w:p>{}<w:sectPr/></w:body></w:document>"#,
        xml_escape(title),
        paragraphs
    );
    zip_package(&[
        ("[Content_Types].xml", r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#.to_owned()),
        ("_rels/.rels", r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#.to_owned()),
        ("word/document.xml", document),
    ])
}

fn build_odf(mime: &str, title: &str, content: &str, kind: OdfKind) -> Result<Vec<u8>, String> {
    let body = match kind {
        OdfKind::Text => content.split('\n').map(|line| format!("<text:p>{}</text:p>", xml_escape(line))).collect::<Vec<_>>().join(""),
        OdfKind::Spreadsheet => format!("<table:table table:name=\"Sheet1\">{}</table:table>", content.split('\n').map(|line| format!("<table:table-row>{}</table:table-row>", line.split('\t').map(|cell| format!("<table:table-cell office:value-type=\"string\"><text:p>{}</text:p></table:table-cell>", xml_escape(cell))).collect::<Vec<_>>().join(""))).collect::<Vec<_>>().join("")),
        OdfKind::Presentation => content.split('\n').filter(|line| !line.trim().is_empty()).map(|line| format!("<draw:page draw:name=\"page\"><draw:frame><draw:text-box><text:p>{}</text:p></draw:text-box></draw:frame></draw:page>", xml_escape(line))).collect::<Vec<_>>().join(""),
    };
    let namespaces = "xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" xmlns:table=\"urn:oasis:names:tc:opendocument:xmlns:table:1.0\" xmlns:draw=\"urn:oasis:names:tc:opendocument:xmlns:drawing:1.0\"";
    let content_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content {namespaces} office:version="1.3"><office:body><office:{body_name}><text:p>{title}</text:p>{body}</office:{body_name}></office:body></office:document-content>"#,
        body_name = match kind {
            OdfKind::Text => "text",
            OdfKind::Spreadsheet => "spreadsheet",
            OdfKind::Presentation => "presentation",
        },
        title = xml_escape(title)
    );
    zip_package_with_mime(&[
        ("mimetype", mime.to_owned(), false),
        ("content.xml", content_xml, true),
        (
            "META-INF/manifest.xml",
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.3"><manifest:file-entry manifest:full-path="/" manifest:media-type="{mime}"/><manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/></manifest:manifest>"#
            ),
            true,
        ),
    ])
}

#[derive(Clone, Copy)]
enum OdfKind {
    Text,
    Spreadsheet,
    Presentation,
}

fn build_xlsx(
    sheets: Option<&[Vec<Vec<String>>]>,
    title: &str,
    content: &str,
) -> Result<Vec<u8>, String> {
    let worksheets = sheets.map(ToOwned::to_owned).unwrap_or_else(|| {
        vec![content
            .lines()
            .map(|line| vec![line.to_owned()])
            .chain(std::iter::once(vec![title.to_owned()]))
            .collect()]
    });
    let mut entries: Vec<(String, String)> = vec![
        ("[Content_Types].xml".into(), r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/></Types>"#.into()),
        ("_rels/.rels".into(), r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#.into()),
    ];
    let mut workbook_sheets = String::new();
    let mut workbook_rels = String::new();
    for (index, rows) in worksheets.iter().enumerate() {
        let number = index + 1;
        workbook_sheets.push_str(&format!(
            "<sheet name=\"Sheet{}\" sheetId=\"{}\" r:id=\"rId{}\"/>",
            number, number, number
        ));
        workbook_rels.push_str(&format!("<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{}.xml\"/>" , number, number));
        let xml_rows = rows
            .iter()
            .enumerate()
            .map(|(row_index, row)| {
                let cells = row
                    .iter()
                    .enumerate()
                    .map(|(column_index, value)| {
                        format!(
                            "<c r=\"{}{}\" t=\"inlineStr\"><is><t>{}</t></is></c>",
                            column_name(column_index),
                            row_index + 1,
                            xml_escape(value)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("");
                format!("<row r=\"{}\">{}</row>", row_index + 1, cells)
            })
            .collect::<Vec<_>>()
            .join("");
        entries.push((format!("xl/worksheets/sheet{number}.xml"), format!(r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{xml_rows}</sheetData></worksheet>"#)));
    }
    entries.push(("xl/workbook.xml".into(), format!(r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets>{workbook_sheets}</sheets></workbook>"#)));
    entries.push(("xl/_rels/workbook.xml.rels".into(), format!(r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{workbook_rels}</Relationships>"#)));
    let refs: Vec<(&str, String)> = entries
        .iter()
        .map(|(name, value)| (name.as_str(), value.clone()))
        .collect();
    zip_package(&refs)
}

fn build_ods(
    sheets: Option<&[Vec<Vec<String>>]>,
    title: &str,
    content: &str,
) -> Result<Vec<u8>, String> {
    let rows = sheets
        .and_then(|value| value.first().cloned())
        .unwrap_or_else(|| {
            vec![
                vec![title.to_owned()],
                content.lines().map(ToOwned::to_owned).collect(),
            ]
        });
    let content = rows
        .iter()
        .map(|row| row.join("\t"))
        .collect::<Vec<_>>()
        .join("\n");
    build_odf(
        "application/vnd.oasis.opendocument.spreadsheet",
        title,
        &content,
        OdfKind::Spreadsheet,
    )
}

fn build_pptx(title: &str, content: &str) -> Result<Vec<u8>, String> {
    let paragraphs = format!("{}\n{}", title, content)
        .split('\n')
        .map(|line| format!("<a:p><a:r><a:t>{}</a:t></a:r></a:p>", xml_escape(line)))
        .collect::<Vec<_>>()
        .join("");
    zip_package(&[
        ("[Content_Types].xml", r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/ppt/slides/slide1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/></Types>"#.into()),
        ("_rels/.rels", r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/></Relationships>"#.into()),
        ("ppt/presentation.xml", r#"<?xml version="1.0" encoding="UTF-8"?><p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>"#.into()),
        ("ppt/_rels/presentation.xml.rels", r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/></Relationships>"#.into()),
        ("ppt/slides/slide1.xml", format!(r#"<?xml version="1.0" encoding="UTF-8"?><p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody><a:bodyPr/><a:lstStyle/>{paragraphs}</p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#)),
    ])
}

fn build_odp(title: &str, content: &str) -> Result<Vec<u8>, String> {
    build_odf(
        "application/vnd.oasis.opendocument.presentation",
        title,
        content,
        OdfKind::Presentation,
    )
}

fn build_csv(sheets: Option<&[Vec<Vec<String>>]>, content: &str) -> Result<Vec<u8>, String> {
    let text = match sheets {
        Some(rows) => rows
            .first()
            .map(|rows| {
                rows.iter()
                    .map(|row| {
                        row.iter()
                            .map(|cell| csv_escape(cell))
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default(),
        None => content.to_owned(),
    };
    Ok(text.into_bytes())
}

fn csv_escape(value: &str) -> String {
    if value.contains([',', '\n', '\r', '"']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

fn parse_csv_line(line: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '"' {
            if quoted && chars.peek() == Some(&'"') {
                cell.push('"');
                chars.next();
            } else {
                quoted = !quoted;
            }
        } else if ch == ',' && !quoted {
            result.push(std::mem::take(&mut cell));
        } else {
            cell.push(ch);
        }
    }
    result.push(cell);
    result
}

fn build_pdf(title: &str, content: &str) -> Result<Vec<u8>, String> {
    let printable = format!("{}\n{}", title, content);
    if !printable.is_ascii() {
        return Err(
            "portable PDF export currently requires ASCII text; use DOCX/ODT for Unicode"
                .to_owned(),
        );
    }
    let lines = printable
        .lines()
        .take(48)
        .map(pdf_escape)
        .collect::<Vec<_>>();
    let stream = format!(
        "BT /F1 11 Tf 50 790 Td 14 TL {} T* ET",
        lines
            .iter()
            .map(|line| format!("({}) Tj", line))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_owned(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{}\nendstream", stream.len(), stream),
    ];
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize];
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", index + 1, object).as_bytes());
    }
    let xref = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets.iter().skip(1) {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            objects.len() + 1,
            xref
        )
        .as_bytes(),
    );
    Ok(pdf)
}

fn pdf_escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)")
}

fn extract_pdf_text(bytes: &[u8]) -> Result<String, String> {
    if !bytes.starts_with(b"%PDF-") {
        return Err("invalid PDF header".to_owned());
    }
    let source = String::from_utf8_lossy(bytes);
    let mut lines = Vec::new();
    let mut index = 0usize;
    while let Some(offset) = source[index..].find('(') {
        index += offset + 1;
        let mut value = String::new();
        let mut escaped = false;
        let mut closed = false;
        for ch in source[index..].chars() {
            if escaped {
                value.push(ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == ')' {
                closed = true;
                break;
            } else {
                value.push(ch);
            }
        }
        if !value.is_empty() {
            lines.push(value);
        }
        if !closed {
            break;
        }
        if let Some(end) = source[index..].find(')') {
            index += end + 1;
        } else {
            break;
        }
    }
    Ok(lines.join("\n"))
}

fn zip_package(entries: &[(&str, String)]) -> Result<Vec<u8>, String> {
    let values = entries
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone(), true))
        .collect::<Vec<_>>();
    let refs = values
        .iter()
        .map(|(name, value, compressed)| (name.as_str(), value.clone(), *compressed))
        .collect::<Vec<_>>();
    zip_package_with_mime(&refs)
}

fn zip_package_with_mime(entries: &[(&str, String, bool)]) -> Result<Vec<u8>, String> {
    let cursor = Cursor::new(Vec::new());
    let mut writer = ZipWriter::new(cursor);
    for (name, value, compressed) in entries {
        let options = SimpleFileOptions::default().compression_method(if *compressed {
            CompressionMethod::Deflated
        } else {
            CompressionMethod::Stored
        });
        writer
            .start_file(name, options)
            .map_err(|error| error.to_string())?;
        writer
            .write_all(value.as_bytes())
            .map_err(|error| error.to_string())?;
    }
    Ok(writer
        .finish()
        .map_err(|error| error.to_string())?
        .into_inner())
}

fn read_zip_entry(bytes: &[u8], name: &str) -> Result<String, String> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|error| error.to_string())?;
    let mut entry = archive
        .by_name(name)
        .map_err(|error| format!("missing {name}: {error}"))?;
    let mut value = String::new();
    entry
        .read_to_string(&mut value)
        .map_err(|error| error.to_string())?;
    Ok(value)
}

fn column_name(mut index: usize) -> String {
    let mut name = String::new();
    index += 1;
    while index > 0 {
        let remainder = (index - 1) % 26;
        name.insert(0, (b'A' + remainder as u8) as char);
        index = (index - 1) / 26;
    }
    name
}

fn build_document_bytes(
    format: DocumentFormat,
    title: &str,
    content: &str,
    sheets: Option<&[Vec<Vec<String>>]>,
) -> Result<Vec<u8>, String> {
    match format {
        DocumentFormat::Txt => Ok(content.as_bytes().to_vec()),
        DocumentFormat::Markdown => Ok(format!("# {}\n\n{}\n", title.trim(), content).into_bytes()),
        DocumentFormat::Docx => build_docx(title, content),
        DocumentFormat::Odt => build_odf(
            "application/vnd.oasis.opendocument.text",
            title,
            content,
            OdfKind::Text,
        ),
        DocumentFormat::Xlsx => build_xlsx(sheets, title, content),
        DocumentFormat::Ods => build_ods(sheets, title, content),
        DocumentFormat::Pptx => build_pptx(title, content),
        DocumentFormat::Odp => build_odp(title, content),
        DocumentFormat::Csv => build_csv(sheets, content),
        DocumentFormat::Pdf => build_pdf(title, content),
    }
}

fn verify_built_document(format: DocumentFormat, bytes: &[u8]) -> Result<(), String> {
    extract(format, bytes)
        .map(|_| ())
        .map_err(|error| format!("Не удалось проверить созданный документ: {error}"))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn modified_ms(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn safe_relative(value: &str) -> Result<PathBuf, String> {
    if value.contains('\0') {
        return Err("path contains NUL".to_owned());
    }
    let path = Path::new(value);
    if path.is_absolute() {
        return Err("document path must be relative".to_owned());
    }
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => clean.push(part),
            std::path::Component::CurDir => {}
            _ => return Err("document path traversal is not allowed".to_owned()),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("document path is empty".to_owned());
    }
    Ok(clean)
}
fn document_relative(relative: &Path) -> PathBuf {
    PathBuf::from("documents").join(relative)
}
fn slash_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}
#[cfg(windows)]
fn is_reparse(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}
#[cfg(not(windows))]
fn is_reparse(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn every_document_adapter_round_trips_content() {
        let directory = tempdir().unwrap();
        let service = DocumentService::open(directory.path()).unwrap();
        for extension in ["docx", "odt", "xlsx", "ods", "pptx", "odp", "txt", "md"] {
            let created = service
                .create(CreateDocumentInput {
                    path: format!("sample.{extension}"),
                    title: "Отчёт UAW".into(),
                    content: "Проверка документа\nВторая строка".into(),
                    sheets: None,
                })
                .unwrap();
            assert!(
                created.text.contains("Проверка документа"),
                "{extension}: {}",
                created.text
            );
            assert!(
                created.text.contains("Отчёт UAW") || matches!(extension, "txt" | "csv"),
                "{extension}: {}",
                created.text
            );
        }
        let csv = service
            .create(CreateDocumentInput {
                path: "table.csv".into(),
                title: "table".into(),
                content: String::new(),
                sheets: Some(vec![vec![
                    vec!["A".into(), "B".into()],
                    vec!["1".into(), "значение".into()],
                ]]),
            })
            .unwrap();
        assert!(csv.text.contains("значение"));
        let pdf = service
            .create(CreateDocumentInput {
                path: "print.pdf".into(),
                title: "UAW report".into(),
                content: "Inspection passed".into(),
                sheets: None,
            })
            .unwrap();
        assert!(pdf.text.contains("UAW report") && pdf.text.contains("Inspection passed"));
    }

    #[test]
    fn conversion_reuses_extracted_text_and_rejects_traversal() {
        let directory = tempdir().unwrap();
        let service = DocumentService::open(directory.path()).unwrap();
        service
            .create(CreateDocumentInput {
                path: "source.docx".into(),
                title: "Title".into(),
                content: "Body text".into(),
                sheets: None,
            })
            .unwrap();
        let converted = service
            .convert(ConvertDocumentInput {
                source: "source.docx".into(),
                destination: "export.md".into(),
                overwrite: false,
            })
            .unwrap();
        assert!(converted.text.contains("Body text"));
        assert!(service.read("../metadata/uaw.db").is_err());
    }

    #[test]
    fn edits_use_revisions_history_and_recoverable_delete() {
        let directory = tempdir().unwrap();
        let service = DocumentService::open(directory.path()).unwrap();
        let first = service
            .create(CreateDocumentInput {
                path: "notes/plan.txt".into(),
                title: "План".into(),
                content: "Первая версия".into(),
                sheets: None,
            })
            .unwrap();
        let saved = service
            .save(SaveDocumentInput {
                path: first.path.clone(),
                title: "План".into(),
                content: "Вторая версия".into(),
                sheets: None,
                expected_revision: Some(first.revision.clone()),
            })
            .unwrap();
        assert_eq!(saved.text, "Вторая версия");
        assert!(service
            .save(SaveDocumentInput {
                path: first.path.clone(),
                title: "План".into(),
                content: "Устаревшая запись".into(),
                sheets: None,
                expected_revision: Some(first.revision.clone()),
            })
            .is_err());
        let history = service.history(&first.path).unwrap();
        assert_eq!(history.len(), 1);
        let restored = service
            .restore(RestoreDocumentInput {
                path: first.path.clone(),
                revision: history[0].revision.clone(),
                expected_revision: Some(saved.revision.clone()),
            })
            .unwrap();
        assert_eq!(restored.text, "Первая версия");
        service.delete(&first.path).unwrap();
        assert!(service.list().unwrap().is_empty());
        assert!(service.read(&first.path).is_err());
    }

    #[test]
    fn interrupted_atomic_replace_is_restored_before_first_read() {
        let directory = tempdir().unwrap();
        let service = DocumentService::open(directory.path()).unwrap();
        let created = service
            .create(CreateDocumentInput {
                path: "recovered.txt".into(),
                title: "".into(),
                content: "previous".into(),
                sheets: None,
            })
            .unwrap();
        let documents = directory.path().join("documents");
        std::fs::rename(
            documents.join("recovered.txt"),
            documents.join(".recovered.txt.uaw-old"),
        )
        .unwrap();
        std::fs::write(documents.join(".recovered.txt.uaw-tmp-1"), b"partial").unwrap();
        drop(service);
        let reopened = DocumentService::open(directory.path()).unwrap();
        assert_eq!(reopened.read(&created.path).unwrap().text, "previous");
        assert!(!documents.join(".recovered.txt.uaw-tmp-1").exists());
    }
}
