//! Files on their way to and from a server's folder.

use crate::{
    Game, Games,
    web::{Saved, disk},
};
use jadro_containers::contract::{Call, FileCall};
use jadro_link::{Fault, Reply};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha512};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub struct Upload {
    pub game: String,
    pub name: String,
    pub size: u64,
    pub offset: u64,
    pub complete: bool,
    pub at: Instant,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub folder: bool,
    pub size: u64,
    pub modified: i64,
    pub path: String,
}

pub enum Content {
    File(PathBuf),
    Text(Vec<u8>),
}

pub fn sha512(data: &[u8]) -> String {
    hex::encode(Sha512::digest(data))
}

impl Games {
    pub(crate) async fn ask<T: DeserializeOwned>(&self, game: &Game, call: Call) -> Reply<T> {
        self.hub
            .ask(&game.machine, &call, Duration::from_secs(1800))
            .await
    }
    fn file(game: &Game, file: FileCall) -> Call {
        Call::GameFiles {
            id: game.id.clone(),
            image: game.doc.image.clone(),
            file,
        }
    }
    /// Work on files whose answer is text or nothing.
    pub(crate) async fn files(&self, game: &Game, file: FileCall) -> Reply<Vec<u8>> {
        let work = async {
            let mut session = self
                .hub
                .open(&game.machine, &Self::file(game, file))
                .await?;
            session.finish().await?;
            session.collect(16 << 20).await
        };
        tokio::time::timeout(Duration::from_secs(3600), work)
            .await
            .map_err(|_| Fault::new(504, "The machine took too long"))?
    }
    pub(crate) async fn list(&self, game: &Game, path: &str, depth: u8) -> Reply<Vec<Entry>> {
        let call = FileCall::List {
            path: path.into(),
            depth,
        };
        let data = self.files(game, call).await?;
        let prefix = if path.is_empty() {
            String::new()
        } else {
            format!("{path}/")
        };
        let text = String::from_utf8_lossy(&data);
        Ok(text
            .split('\0')
            .filter_map(|row| {
                let mut parts = row.splitn(4, '\t');
                let kind = parts.next()?;
                let size = parts.next()?.parse().ok()?;
                let modified = parts.next()?.split('.').next()?.parse().ok()?;
                // Links are left out: nothing here should follow one.
                matches!(kind, "f" | "d").then_some(())?;
                let path = format!("{prefix}{}", parts.next()?);
                Some(Entry {
                    folder: kind == "d",
                    size,
                    modified,
                    path,
                })
            })
            .collect())
    }
    /// A file's bytes, or None when there is no such file.
    pub(crate) async fn read(&self, game: &Game, path: &str) -> Reply<Option<Vec<u8>>> {
        match self.files(game, FileCall::Read { path: path.into() }).await {
            Ok(data) => Ok(Some(data)),
            Err(fault) if fault.status == 404 => Ok(None),
            Err(fault) => Err(fault),
        }
    }
    pub(crate) async fn write(&self, game: &Game, path: &str, data: &[u8]) -> Reply<()> {
        let call = FileCall::Write {
            path: path.into(),
            sha512: sha512(data),
        };
        let mut session = self
            .hub
            .open(&game.machine, &Self::file(game, call))
            .await?;
        session.send(data).await?;
        session.finish().await?;
        session.collect(1024).await.map(drop)
    }
    pub(crate) async fn remove(&self, game: &Game, paths: Vec<String>) -> Reply<()> {
        if paths.is_empty() {
            return Ok(());
        }
        self.files(game, FileCall::Remove { paths }).await.map(drop)
    }
    pub(crate) async fn rename(&self, game: &Game, from: &str, to: &str) -> Reply<()> {
        let call = FileCall::Move {
            from: from.into(),
            to: to.into(),
        };
        self.files(game, call).await.map(drop)
    }

    /// Puts many files into the server's folder in one checked step.
    pub(crate) async fn unpack(
        &self,
        game: &Game,
        scratch: &Path,
        files: Vec<(String, Content)>,
    ) -> Reply<()> {
        if files.is_empty() {
            return Ok(());
        }
        let bundle = scratch.join(format!("{}.tar", uuid::Uuid::new_v4()));
        let target = bundle.clone();
        let hash = tokio::task::spawn_blocking(move || -> std::io::Result<String> {
            let mut tar = tar::Builder::new(std::fs::File::create(&target)?);
            for (path, content) in files {
                let mut header = tar::Header::new_gnu();
                header.set_mode(0o644);
                header.set_entry_type(tar::EntryType::Regular);
                match content {
                    Content::File(file) => {
                        let file = std::fs::File::open(file)?;
                        header.set_size(file.metadata()?.len());
                        tar.append_data(&mut header, path, file)?;
                    }
                    Content::Text(data) => {
                        header.set_size(data.len() as u64);
                        tar.append_data(&mut header, path, &data[..])?;
                    }
                }
            }
            tar.into_inner()?.sync_all()?;
            let mut hash = Sha512::new();
            std::io::copy(&mut std::fs::File::open(&target)?, &mut hash)?;
            Ok(hex::encode(hash.finalize()))
        })
        .await
        .map_err(|_| Fault::internal())?
        .map_err(disk)?;
        let call = Self::file(game, FileCall::Unpack { sha512: hash });
        let mut session = self.hub.open(&game.machine, &call).await?;
        let mut file = tokio::fs::File::open(&bundle).await.map_err(disk)?;
        let mut buffer = vec![0; jadro_link::CHUNK];
        loop {
            let count = file.read(&mut buffer).await.map_err(disk)?;
            if count == 0 {
                break;
            }
            session.send(&buffer[..count]).await?;
        }
        session.finish().await?;
        session.collect(1024).await?;
        let _ = tokio::fs::remove_file(&bundle).await;
        Ok(())
    }

    /// The finished upload with this ID.
    pub(crate) async fn uploaded(&self, game: &str, id: &str) -> Reply<(String, Saved)> {
        let uploads = self.uploads.lock().await;
        let upload = uploads
            .get(id)
            .filter(|u| u.game == game && u.complete)
            .ok_or_else(|| Fault::new(404, "The upload isn't there any more"))?;
        let (name, path) = (upload.name.clone(), self.root.join("uploads").join(id));
        drop(uploads);
        let file = path.clone();
        tokio::task::spawn_blocking(move || -> std::io::Result<Saved> {
            let mut data = std::fs::File::open(&file)?;
            let (mut one, mut five) = (sha1::Sha1::new(), Sha512::new());
            let size = std::io::copy(&mut data, &mut one)?;
            std::io::Seek::rewind(&mut data)?;
            std::io::copy(&mut data, &mut five)?;
            Ok(Saved {
                path: file,
                size,
                sha1: hex::encode(one.finalize()),
                sha512: hex::encode(five.finalize()),
            })
        })
        .await
        .map_err(|_| Fault::internal())?
        .map(|saved| (name, saved))
        .map_err(disk)
    }

    pub(crate) async fn upload_start(&self, game: &str, name: &str, size: u64) -> Reply<String> {
        let kind = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
        if !matches!(kind.as_deref(), Some("jar" | "mrpack" | "zip"))
            || name.contains('/')
            || !jadro_containers::contract::valid_path(name)
        {
            return Err(Fault::invalid("Choose a .jar, .mrpack or .zip file"));
        }
        if size == 0 || size > crate::web::LARGEST {
            return Err(Fault::new(413, "The file must be at most 2 GB"));
        }
        let mut uploads = self.uploads.lock().await;
        let old: Vec<String> = uploads
            .iter()
            .filter(|(_, u)| u.at.elapsed() > Duration::from_secs(86400))
            .map(|(id, _)| id.clone())
            .collect();
        for id in old {
            uploads.remove(&id);
            let _ = tokio::fs::remove_file(self.root.join("uploads").join(id)).await;
        }
        if uploads.len() >= 32 {
            return Err(Fault::new(429, "Too many uploads are waiting"));
        }
        let id = uuid::Uuid::new_v4().to_string();
        tokio::fs::write(self.root.join("uploads").join(&id), b"")
            .await
            .map_err(disk)?;
        uploads.insert(
            id.clone(),
            Upload {
                game: game.into(),
                name: name.into(),
                size,
                offset: 0,
                complete: false,
                at: Instant::now(),
            },
        );
        Ok(id)
    }

    pub(crate) async fn upload_bytes(
        &self,
        game: &str,
        id: &str,
        offset: u64,
        data: &[u8],
    ) -> Reply<()> {
        // Held while writing, so two requests can't write at the same offset.
        let mut uploads = self.uploads.lock().await;
        let upload = uploads
            .get_mut(id)
            .filter(|u| u.game == game && !u.complete)
            .ok_or_else(Fault::missing)?;
        if offset != upload.offset {
            return Err(Fault::conflict("The upload is at another position"));
        }
        if offset + data.len() as u64 > upload.size {
            return Err(Fault::new(413, "The file is larger than announced"));
        }
        let path = self.root.join("uploads").join(id);
        let write = async {
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .await?;
            // Drops what an interrupted request may have left behind.
            file.set_len(offset).await?;
            tokio::io::AsyncSeekExt::seek(&mut file, std::io::SeekFrom::End(0)).await?;
            file.write_all(data).await?;
            file.flush().await
        };
        write.await.map_err(disk)?;
        upload.offset += data.len() as u64;
        upload.at = Instant::now();
        Ok(())
    }

    pub(crate) async fn upload_end(&self, game: &str, id: &str, sha256: &str) -> Reply<()> {
        let mut uploads = self.uploads.lock().await;
        let upload = uploads
            .get_mut(id)
            .filter(|u| u.game == game)
            .ok_or_else(Fault::missing)?;
        if upload.offset != upload.size {
            return Err(Fault::conflict("The upload isn't complete"));
        }
        let path = self.root.join("uploads").join(id);
        let found = tokio::task::spawn_blocking(move || -> std::io::Result<String> {
            let mut hash = sha2::Sha256::new();
            std::io::copy(&mut std::fs::File::open(path)?, &mut hash)?;
            Ok(hex::encode(hash.finalize()))
        })
        .await
        .map_err(|_| Fault::internal())?
        .map_err(disk)?;
        if !found.eq_ignore_ascii_case(sha256) {
            uploads.remove(id);
            let _ = tokio::fs::remove_file(self.root.join("uploads").join(id)).await;
            return Err(Fault::invalid("The file arrived damaged"));
        }
        upload.complete = true;
        Ok(())
    }
}
