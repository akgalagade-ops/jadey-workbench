use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use base64::Engine as _;
use crc32fast::Hasher as Crc32Hasher;
use flate2::write::{DeflateEncoder, GzEncoder};
use flate2::Compression;

use crate::models::{DataFormat, ExportProgress, ExportResponse};

/// Progress and cancellation context shared across an active export operation.
pub struct ExportContext {
    pub export_id: String,
    pub cancel_flag: Arc<AtomicBool>,
    progress_cb: Option<Arc<dyn Fn(ExportProgress) + Send + Sync>>,
}

impl ExportContext {
    pub fn new(
        export_id: String,
        cancel_flag: Arc<AtomicBool>,
        progress_cb: Option<Arc<dyn Fn(ExportProgress) + Send + Sync>>,
    ) -> Self {
        Self {
            export_id,
            cancel_flag,
            progress_cb,
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::Relaxed)
    }

    pub fn check_cancelled(&self) -> Result<(), String> {
        if self.is_cancelled() {
            Err("Export cancelled by user".to_string())
        } else {
            Ok(())
        }
    }

    pub fn emit(
        &self,
        phase: &str,
        current_target: Option<&str>,
        targets_completed: usize,
        targets_total: usize,
        records_exported: u64,
        bytes_written: usize,
    ) {
        if let Some(ref cb) = self.progress_cb {
            cb(ExportProgress {
                export_id: self.export_id.clone(),
                phase: phase.to_string(),
                current_target: current_target.map(ToString::to_string),
                targets_completed,
                targets_total,
                records_exported,
                bytes_written,
            });
        }
    }
}

/// Counting wrapper around any `Write` so we can report bytes written during streaming.
struct CountingWriter<W: Write> {
    inner: W,
    written: usize,
}

impl<W: Write> CountingWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner, written: 0 }
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

enum SinkInner {
    FilePlain(CountingWriter<BufWriter<File>>),
    FileGzip(GzEncoder<CountingWriter<BufWriter<File>>>),
    MemoryPlain(Vec<u8>),
    MemoryGzip(GzEncoder<Vec<u8>>),
}

/// Unified streaming output sink supporting direct disk streaming and optional gzip compression.
pub struct ExportSink {
    inner: SinkInner,
    output_path: Option<String>,
    compressed: bool,
    is_binary: bool,
    uncompressed_bytes: usize,
}

impl ExportSink {
    pub fn create(
        output_path: Option<&str>,
        compress: bool,
        is_binary: bool,
    ) -> Result<Self, String> {
        // Don't double-compress ZIP archives
        let effective_gzip = compress && !is_binary;
        let inner = match (output_path, effective_gzip) {
            (Some(path), false) => {
                let file = File::create(path)
                    .map_err(|e| format!("Failed to create export file '{path}': {e}"))?;
                SinkInner::FilePlain(CountingWriter::new(BufWriter::with_capacity(64 * 1024, file)))
            }
            (Some(path), true) => {
                let file = File::create(path)
                    .map_err(|e| format!("Failed to create export file '{path}': {e}"))?;
                let cw = CountingWriter::new(BufWriter::with_capacity(64 * 1024, file));
                SinkInner::FileGzip(GzEncoder::new(cw, Compression::default()))
            }
            (None, false) => SinkInner::MemoryPlain(Vec::new()),
            (None, true) => SinkInner::MemoryGzip(GzEncoder::new(Vec::new(), Compression::default())),
        };

        Ok(Self {
            inner,
            output_path: output_path.map(ToString::to_string),
            compressed: effective_gzip || is_binary,
            is_binary: effective_gzip || is_binary,
            uncompressed_bytes: 0,
        })
    }

    pub fn write_str(&mut self, s: &str) -> Result<(), String> {
        self.write_all(s.as_bytes())
            .map_err(|e| format!("Failed to write export data: {e}"))
    }

    pub fn bytes_written_approx(&self) -> usize {
        match &self.inner {
            SinkInner::FilePlain(cw) => cw.written,
            SinkInner::FileGzip(gz) => gz.get_ref().written.max(self.uncompressed_bytes),
            SinkInner::MemoryPlain(buf) => buf.len(),
            SinkInner::MemoryGzip(gz) => gz.get_ref().len().max(self.uncompressed_bytes),
        }
    }

    /// Clean up a partial output file if an export fails or is cancelled.
    pub fn abort(self) {
        let path = self.output_path.clone();
        drop(self);
        if let Some(p) = path {
            let _ = std::fs::remove_file(p);
        }
    }

    pub fn finish(
        self,
        format: DataFormat,
        suggested_filename: String,
        records_exported: u64,
        warnings: Vec<String>,
    ) -> Result<ExportResponse, String> {
        let compressed = self.compressed;
        let is_binary = self.is_binary;
        let output_path = self.output_path;

        match self.inner {
            SinkInner::FilePlain(mut cw) => {
                cw.flush()
                    .map_err(|e| format!("Failed to flush export file: {e}"))?;
                let bytes_written = cw.written;
                Ok(ExportResponse {
                    format,
                    suggested_filename,
                    records_exported,
                    bytes_written,
                    output_path,
                    content: None,
                    content_base64: None,
                    compressed,
                    warnings,
                })
            }
            SinkInner::FileGzip(gz) => {
                let mut cw = gz
                    .finish()
                    .map_err(|e| format!("Failed to finalize gzip export: {e}"))?;
                cw.flush()
                    .map_err(|e| format!("Failed to flush gzip export file: {e}"))?;
                let bytes_written = cw.written;
                Ok(ExportResponse {
                    format,
                    suggested_filename,
                    records_exported,
                    bytes_written,
                    output_path,
                    content: None,
                    content_base64: None,
                    compressed: true,
                    warnings,
                })
            }
            SinkInner::MemoryPlain(buf) => {
                let bytes_written = buf.len();
                if is_binary {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&buf);
                    Ok(ExportResponse {
                        format,
                        suggested_filename,
                        records_exported,
                        bytes_written,
                        output_path: None,
                        content: None,
                        content_base64: Some(b64),
                        compressed,
                        warnings,
                    })
                } else {
                    let text = String::from_utf8(buf)
                        .map_err(|e| format!("Export output is not valid UTF-8: {e}"))?;
                    Ok(ExportResponse {
                        format,
                        suggested_filename,
                        records_exported,
                        bytes_written,
                        output_path: None,
                        content: Some(text),
                        content_base64: None,
                        compressed: false,
                        warnings,
                    })
                }
            }
            SinkInner::MemoryGzip(gz) => {
                let buf = gz
                    .finish()
                    .map_err(|e| format!("Failed to finalize gzip buffer: {e}"))?;
                let bytes_written = buf.len();
                let b64 = base64::engine::general_purpose::STANDARD.encode(&buf);
                Ok(ExportResponse {
                    format,
                    suggested_filename,
                    records_exported,
                    bytes_written,
                    output_path: None,
                    content: None,
                    content_base64: Some(b64),
                    compressed: true,
                    warnings,
                })
            }
        }
    }
}

impl Write for ExportSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = match &mut self.inner {
            SinkInner::FilePlain(w) => w.write(buf)?,
            SinkInner::FileGzip(w) => w.write(buf)?,
            SinkInner::MemoryPlain(w) => w.write(buf)?,
            SinkInner::MemoryGzip(w) => w.write(buf)?,
        };
        self.uncompressed_bytes += n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.inner {
            SinkInner::FilePlain(w) => w.flush(),
            SinkInner::FileGzip(w) => w.flush(),
            SinkInner::MemoryPlain(w) => w.flush(),
            SinkInner::MemoryGzip(w) => w.flush(),
        }
    }
}

/// Minimal standards-compliant ZIP archive writer (Deflate via `flate2` + `crc32fast`),
/// used for packaging multi-table CSV exports into a single `.zip` file.
pub struct SimpleZipWriter<W: Write> {
    writer: W,
    offset: u64,
    entries: Vec<ZipCentralDirEntry>,
}

struct ZipCentralDirEntry {
    name: Vec<u8>,
    crc32: u32,
    compressed_size: u32,
    uncompressed_size: u32,
    local_header_offset: u32,
}

impl<W: Write> SimpleZipWriter<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            offset: 0,
            entries: Vec::new(),
        }
    }

    /// Add a file entry to the ZIP archive using Deflate compression.
    pub fn add_file(&mut self, name: &str, data: &[u8]) -> Result<(), String> {
        let mut hasher = Crc32Hasher::new();
        hasher.update(data);
        let crc = hasher.finalize();

        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(data)
            .map_err(|e| format!("ZIP deflate error: {e}"))?;
        let compressed = encoder
            .finish()
            .map_err(|e| format!("ZIP deflate finish error: {e}"))?;

        let name_bytes = name.as_bytes().to_vec();
        if name_bytes.len() > u16::MAX as usize {
            return Err(format!("ZIP entry filename too long: '{name}'"));
        }
        let local_offset = u32::try_from(self.offset)
            .map_err(|_| "ZIP archive exceeds 4 GiB standard ZIP32 limit".to_string())?;
        let comp_len = u32::try_from(compressed.len())
            .map_err(|_| format!("ZIP entry '{name}' compressed size exceeds 4 GiB"))?;
        let uncomp_len = u32::try_from(data.len())
            .map_err(|_| format!("ZIP entry '{name}' uncompressed size exceeds 4 GiB"))?;

        // Local file header (30 bytes + filename)
        let mut header = Vec::with_capacity(30 + name_bytes.len());
        header.extend_from_slice(&0x0403_4b50u32.to_le_bytes()); // signature
        header.extend_from_slice(&20u16.to_le_bytes()); // version needed (2.0)
        header.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 filename flag
        header.extend_from_slice(&8u16.to_le_bytes()); // compression method: deflate
        header.extend_from_slice(&0u16.to_le_bytes()); // mod time
        header.extend_from_slice(&0u16.to_le_bytes()); // mod date
        header.extend_from_slice(&crc.to_le_bytes());
        header.extend_from_slice(&comp_len.to_le_bytes());
        header.extend_from_slice(&uncomp_len.to_le_bytes());
        header.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes()); // extra field length
        header.extend_from_slice(&name_bytes);

        self.writer
            .write_all(&header)
            .map_err(|e| format!("ZIP header write error: {e}"))?;
        self.writer
            .write_all(&compressed)
            .map_err(|e| format!("ZIP data write error: {e}"))?;

        self.offset += (header.len() + compressed.len()) as u64;
        self.entries.push(ZipCentralDirEntry {
            name: name_bytes,
            crc32: crc,
            compressed_size: comp_len,
            uncompressed_size: uncomp_len,
            local_header_offset: local_offset,
        });
        Ok(())
    }

    pub fn finish(mut self) -> Result<W, String> {
        let cd_offset = u32::try_from(self.offset)
            .map_err(|_| "ZIP archive exceeds 4 GiB standard ZIP32 limit".to_string())?;
        let entry_count = u16::try_from(self.entries.len())
            .map_err(|_| "ZIP archive exceeds 65,535 entries standard ZIP32 limit".to_string())?;
        let mut cd_size: u32 = 0;

        for entry in &self.entries {
            let mut rec = Vec::with_capacity(46 + entry.name.len());
            rec.extend_from_slice(&0x0201_4b50u32.to_le_bytes()); // central dir signature
            rec.extend_from_slice(&20u16.to_le_bytes()); // version made by
            rec.extend_from_slice(&20u16.to_le_bytes()); // version needed
            rec.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
            rec.extend_from_slice(&8u16.to_le_bytes()); // deflate
            rec.extend_from_slice(&0u16.to_le_bytes()); // mod time
            rec.extend_from_slice(&0u16.to_le_bytes()); // mod date
            rec.extend_from_slice(&entry.crc32.to_le_bytes());
            rec.extend_from_slice(&entry.compressed_size.to_le_bytes());
            rec.extend_from_slice(&entry.uncompressed_size.to_le_bytes());
            rec.extend_from_slice(&(entry.name.len() as u16).to_le_bytes());
            rec.extend_from_slice(&0u16.to_le_bytes()); // extra len
            rec.extend_from_slice(&0u16.to_le_bytes()); // comment len
            rec.extend_from_slice(&0u16.to_le_bytes()); // disk start
            rec.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            rec.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            rec.extend_from_slice(&entry.local_header_offset.to_le_bytes());
            rec.extend_from_slice(&entry.name);

            self.writer
                .write_all(&rec)
                .map_err(|e| format!("ZIP central dir write error: {e}"))?;
            cd_size = cd_size
                .checked_add(rec.len() as u32)
                .ok_or_else(|| "ZIP central directory exceeds 4 GiB limit".to_string())?;
        }

        // End of Central Directory (22 bytes)
        let mut eocd = Vec::with_capacity(22);
        eocd.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes()); // disk num
        eocd.extend_from_slice(&0u16.to_le_bytes()); // disk with cd
        eocd.extend_from_slice(&entry_count.to_le_bytes());
        eocd.extend_from_slice(&entry_count.to_le_bytes());
        eocd.extend_from_slice(&cd_size.to_le_bytes());
        eocd.extend_from_slice(&cd_offset.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes()); // comment len

        self.writer
            .write_all(&eocd)
            .map_err(|e| format!("ZIP EOCD write error: {e}"))?;
        self.writer
            .flush()
            .map_err(|e| format!("ZIP flush error: {e}"))?;

        Ok(self.writer)
    }
}

/// Sanitize a table/collection name into a safe filename component.
pub fn safe_filename_part(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Build a descriptive suggested filename for an export.
pub fn build_suggested_filename(
    db_name: &str,
    targets: &[String],
    format: DataFormat,
    is_zip: bool,
    compress: bool,
) -> String {
    let base = if targets.len() == 1 {
        format!(
            "{}_{}_export",
            safe_filename_part(db_name),
            safe_filename_part(&targets[0])
        )
    } else {
        format!("{}_export", safe_filename_part(db_name))
    };

    if is_zip {
        format!("{base}.zip")
    } else {
        let ext = match format {
            DataFormat::Sql => "sql",
            DataFormat::Json => "json",
            DataFormat::Ndjson => "ndjson",
            DataFormat::Csv => "csv",
        };
        if compress {
            format!("{base}.{ext}.gz")
        } else {
            format!("{base}.{ext}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_simple_zip_writer_creates_valid_header_and_eocd() {
        let mut zip = SimpleZipWriter::new(Vec::new());
        zip.add_file("users.csv", b"id,name\n1,Alice\n").unwrap();
        zip.add_file("orders.csv", b"id,total\n10,42.5\n").unwrap();
        let bytes = zip.finish().unwrap();

        // Starts with PK\x03\x04 local file header signature
        assert_eq!(&bytes[0..4], &0x0403_4b50u32.to_le_bytes());
        // Ends with EOCD signature 22 bytes from end
        let eocd_start = bytes.len() - 22;
        assert_eq!(&bytes[eocd_start..eocd_start + 4], &0x0605_4b50u32.to_le_bytes());
    }

    #[test]
    fn test_export_sink_gzip_memory() {
        let mut sink = ExportSink::create(None, true, false).unwrap();
        sink.write_str("SELECT 1;\n").unwrap();
        let res = sink
            .finish(DataFormat::Sql, "test.sql.gz".to_string(), 1, vec![])
            .unwrap();
        assert!(res.compressed);
        assert!(res.content.is_none());
        assert!(res.content_base64.is_some());
        assert!(res.bytes_written > 0);
    }
}
