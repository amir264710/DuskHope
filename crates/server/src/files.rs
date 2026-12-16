use std::sync::Arc;

use duskhope_protocol::{encode_frame, FileReq, FileResp};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tracing::info;

use crate::state::State;

async fn reply(sock: &mut TcpStream, r: FileResp) -> anyhow::Result<()> {
    sock.write_all(&encode_frame(&r)?).await?;
    Ok(())
}

/// Strip any path components and control characters from a client-supplied name.
fn sanitize(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = base.chars().filter(|c| !c.is_control()).take(128).collect();
    if clean.trim().is_empty() { "file".into() } else { clean }
}

pub async fn handle(state: Arc<State>, mut sock: TcpStream, req: FileReq) -> anyhow::Result<()> {
    match req {
        FileReq::Upload { token, name, size } => {
            let Some(user) = state.auth_token(&token) else {
                return reply(&mut sock, FileResp::Err("unauthorized".into())).await;
            };
            if size == 0 || size > state.max_file_bytes {
                return reply(&mut sock, FileResp::Err("file size not allowed".into())).await;
            }
            let info = state.register_file(&user, sanitize(&name), size);
            let path = state.files_dir.join(format!("{}.bin", info.id));
            reply(&mut sock, FileResp::Ok { size }).await?;

            let mut f = File::create(&path).await?;
            let copied = tokio::io::copy(&mut (&mut sock).take(size), &mut f).await?;
            f.flush().await?;
            if copied != size {
                let _ = tokio::fs::remove_file(&path).await;
                anyhow::bail!("upload truncated");
            }
            info!("{} shared {} ({} bytes)", user.name, info.name, size);
            state.publish_file(info);
            reply(&mut sock, FileResp::Ok { size }).await
        }
        FileReq::Download { token, id } => {
            if state.auth_token(&token).is_none() {
                return reply(&mut sock, FileResp::Err("unauthorized".into())).await;
            }
            let Some(info) = state.file(id) else {
                return reply(&mut sock, FileResp::Err("no such file".into())).await;
            };
            let mut f = File::open(state.files_dir.join(format!("{}.bin", info.id))).await?;
            reply(&mut sock, FileResp::Ok { size: info.size }).await?;
            tokio::io::copy(&mut f, &mut sock).await?;
            Ok(())
        }
    }
}
