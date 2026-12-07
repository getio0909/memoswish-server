use memoswish_core::{CoreError, CoreResult, ids::new_id};
use std::{
    fs,
    net::SocketAddr,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};
use tokio::{
    net::{TcpStream, UnixListener},
    task::{JoinHandle, JoinSet},
};

pub(super) struct LoopbackRelay {
    directory: PathBuf,
    task: JoinHandle<()>,
}

impl LoopbackRelay {
    pub(super) fn start(addresses: Vec<SocketAddr>, port: u16) -> CoreResult<Self> {
        let directory = std::env::temp_dir().join(new_id());
        fs::DirBuilder::new().mode(0o700).create(&directory).map_err(CoreError::internal)?;
        // SQLx 0.8 用同一 host 字段拨号和验名。只替换传输套接字，TLS 仍直接与 PG 协商。
        let listener = match UnixListener::bind(directory.join(format!(".s.PGSQL.{port}"))) {
            Ok(listener) => listener,
            Err(err) => {
                let _ = fs::remove_dir(&directory);
                return Err(CoreError::internal(err));
            }
        };
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let Ok((mut client, _)) = accepted else { break };
                        let addresses = addresses.clone();
                        connections.spawn(async move {
                            // 只尝试已验证的地址，保持解析顺序及 IPv4/IPv6 回退。
                            if let Ok(mut upstream) = TcpStream::connect(addresses.as_slice()).await {
                                let _ = upstream.set_nodelay(true);
                                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                            }
                        });
                    }
                    _ = connections.join_next(), if !connections.is_empty() => {}
                }
            }
        });
        Ok(Self { directory, task })
    }

    pub(super) fn directory(&self) -> &Path {
        &self.directory
    }
}

impl Drop for LoopbackRelay {
    fn drop(&mut self) {
        self.task.abort();
        let _ = fs::remove_dir_all(&self.directory);
    }
}
