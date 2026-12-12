//! Upload & analisis file: POST /api/upload, POST /api/analyze-file,
//! GET /uploads/{nama} — port multer server.js (field `file`, batas
//! 100MB, nama simpan `web_{ts}_{8hex}{ext}` di root/uploads).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Multipart, Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::chat::{ask_blocking, build_engine};
use crate::state::WebState;
use crate::util::{
    err, err400, err404, err500, extname, mime_for_path, now_ms, ok, random_hex8,
    safe_join_existing,
};

pub const MAX_UPLOAD_BYTES: u64 = 100 * 1024 * 1024;

pub struct UploadedFile {
    pub filename: String,
    pub stored_name: String,
    pub path: PathBuf,
    pub size: u64,
    pub mimetype: String,
    pub extension: String,
}

pub enum UploadError {
    TooLarge,
    Message(String),
}

/// Baca multipart: simpan field `file` ke root/uploads sambil
/// menghitung ukuran (413 bila >100MB, file parsial dihapus), field
/// teks lain dikumpulkan (sessionId/prompt analyze-file).
pub async fn receive_upload(
    state: &Arc<WebState>,
    mut multipart: Multipart,
) -> Result<(Option<UploadedFile>, HashMap<String, String>), UploadError> {
    let upload_dir = state.root.join("uploads");
    std::fs::create_dir_all(&upload_dir).map_err(|e| UploadError::Message(e.to_string()))?;
    let mut file: Option<UploadedFile> = None;
    let mut fields: HashMap<String, String> = HashMap::new();

    loop {
        let field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                // Body limit layer terlampaui ≈ file terlalu besar.
                let msg = e.to_string();
                if msg.contains("length limit") || msg.contains("too large") {
                    return Err(UploadError::TooLarge);
                }
                return Err(UploadError::Message(msg));
            }
        };
        let name = field.name().unwrap_or("").to_string();
        let filename = field.file_name().map(str::to_string);
        if name == "file" && file.is_none() {
            if let Some(filename) = filename {
                let extension = extname(&filename);
                let stored_name = format!("web_{}_{}{}", now_ms(), random_hex8(), extension);
                let path = upload_dir.join(&stored_name);
                let mimetype = field
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_string();
                let mut field = field;
                let mut size: u64 = 0;
                let mut buf: Vec<u8> = Vec::new();
                loop {
                    match field.chunk().await {
                        Ok(Some(chunk)) => {
                            size += chunk.len() as u64;
                            if size > MAX_UPLOAD_BYTES {
                                return Err(UploadError::TooLarge);
                            }
                            buf.extend_from_slice(&chunk);
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let msg = e.to_string();
                            if msg.contains("length limit") || msg.contains("too large") {
                                return Err(UploadError::TooLarge);
                            }
                            return Err(UploadError::Message(msg));
                        }
                    }
                }
                std::fs::write(&path, &buf).map_err(|e| UploadError::Message(e.to_string()))?;
                file = Some(UploadedFile {
                    filename,
                    stored_name,
                    path,
                    size,
                    mimetype,
                    extension,
                });
            } else {
                let _ = field.text().await;
            }
        } else {
            match field.text().await {
                Ok(text) => {
                    fields.insert(name, text);
                }
                Err(e) => return Err(UploadError::Message(e.to_string())),
            }
        }
    }
    Ok((file, fields))
}

fn upload_error_response(e: UploadError) -> Response {
    match e {
        UploadError::TooLarge => err(StatusCode::PAYLOAD_TOO_LARGE, "File too large. Max 100MB."),
        UploadError::Message(m) => err500(m),
    }
}

pub async fn upload(State(state): State<Arc<WebState>>, multipart: Multipart) -> Response {
    match receive_upload(&state, multipart).await {
        Ok((Some(file), _)) => ok(json!({
            "type": "file",
            "filename": file.filename,
            "storedName": file.stored_name,
            "path": file.path.display().to_string(),
            "size": file.size,
            "mimetype": file.mimetype,
            "extension": file.extension,
        })),
        Ok((None, _)) => err400("No file uploaded"),
        Err(e) => upload_error_response(e),
    }
}

pub async fn analyze_file(State(state): State<Arc<WebState>>, multipart: Multipart) -> Response {
    let (file, fields) = match receive_upload(&state, multipart).await {
        Ok(pair) => pair,
        Err(e) => return upload_error_response(e),
    };
    // Urutan JS: file dulu, baru sessionId.
    let Some(file) = file else {
        return err400("No file uploaded");
    };
    let Some(session_id) = fields.get("sessionId").filter(|s| !s.is_empty()) else {
        return err400("sessionId required");
    };
    let session_id = session_id.clone();
    let prompt = fields.get("prompt").cloned().unwrap_or_default();
    let size_kb = format!("{:.2}", file.size as f64 / 1024.0);
    let extension = file.extension.trim_start_matches('.').to_string();
    let is_text = file.mimetype.starts_with("text/")
        || ["txt", "md", "json", "csv", "js", "html", "css", "py"].contains(&extension.as_str());
    let user_prompt = if prompt.is_empty() {
        "Tidak ada permintaan spesifik.".to_string()
    } else {
        prompt
    };
    let analysis_prompt = if is_text {
        let mut content = std::fs::read_to_string(&file.path).unwrap_or_default();
        if content.chars().count() > 15_000 {
            content = content.chars().take(15_000).collect::<String>() + "\n... [truncated]";
        }
        format!(
            "User mengupload file teks: \"{}\" ({}KB). {}\n\nKonten file:\n```\n{}\n```\n\nAnalisis file ini sesuai permintaan user.",
            file.filename, size_kb, user_prompt, content
        )
    } else {
        format!(
            "User mengupload file: \"{}\" ({}KB, type: {}). {}\n\nFile disimpan di: {}\n\nLakukan sesuai permintaan user.",
            file.filename,
            size_kb,
            file.mimetype,
            user_prompt,
            file.path.display()
        )
    };

    state.session_store().touch_session(&session_id, None);
    let engine = match build_engine(&state, &session_id) {
        Ok(e) => e,
        Err(e) => return err500(e),
    };
    match ask_blocking(
        engine,
        session_id.clone(),
        analysis_prompt,
        HashMap::new(),
        None,
    )
    .await
    {
        Ok(content) => ok(json!({
            "type": "file_analysis",
            "content": content,
            "fileInfo": {
                "filename": file.filename,
                "storedName": file.stored_name,
                "size": format!("{size_kb}KB"),
                "mimetype": file.mimetype,
                "path": file.path.display().to_string(),
            },
            "sessionId": session_id,
        })),
        Err(e) => err500(e),
    }
}

/// GET /uploads/{*path}: static root/uploads, traversal tertutup,
/// tidak ada → 404 (express static fallthrough:false).
pub async fn serve_upload(
    State(state): State<Arc<WebState>>,
    AxumPath(path): AxumPath<String>,
) -> Response {
    let upload_dir = state.root.join("uploads");
    let Some(full) = safe_join_existing(&upload_dir, &path) else {
        return err404("Not found");
    };
    if !full.is_file() {
        return err404("Not found");
    }
    match std::fs::read(&full) {
        Ok(bytes) => (
            [(axum::http::header::CONTENT_TYPE, mime_for_path(&full))],
            bytes,
        )
            .into_response(),
        Err(_) => err404("Not found"),
    }
}
