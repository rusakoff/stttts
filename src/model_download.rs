use reqwest::blocking::{Client, Response};
use ring::digest::{Context, SHA256};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

pub fn hugging_face(root: &Path, sources: &Value, progress: impl Fn(u8)) -> Result<(), String> {
    let files = sources
        .as_array()
        .expect("model manifest sources")
        .iter()
        .flat_map(|source| {
            source["files"]
                .as_object()
                .expect("model manifest files")
                .iter()
                .map(move |(name, spec)| (source, name, spec))
        });
    let total: u64 = files
        .clone()
        .map(|(_, _, spec)| spec[0].as_u64().expect("model file size"))
        .sum();
    let client = client()?;
    let mut done = 0;
    let mut previous = 0;
    progress(previous);
    for (source, name, spec) in files {
        let size = spec[0].as_u64().expect("model file size");
        let digest = spec[1].as_str().expect("model checksum");
        let path = root
            .join(source["folder"].as_str().expect("model asset folder"))
            .join(name);
        let url = format!(
            "https://huggingface.co/{}/resolve/{}/{name}?download=true",
            source["repo"].as_str().expect("model repository"),
            source["revision"].as_str().expect("model revision")
        );
        file(&client, &url, &path, size, digest, |received| {
            let percent = ((done + received) * 100 / total) as u8;
            if percent != previous {
                previous = percent;
                progress(percent);
            }
        })?;
        done += size;
    }
    if previous < 100 {
        progress(100);
    }
    Ok(())
}

pub fn client() -> Result<Client, String> {
    Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(1800))
        .build()
        .map_err(|error| error.to_string())
}

pub fn file(
    client: &Client,
    url: &str,
    path: &Path,
    size: u64,
    digest: &str,
    mut progress: impl FnMut(u64),
) -> Result<(), String> {
    let error = |message| format!("{} · {message}", path.display());
    let mut buffer = vec![0; 1024 * 1024];
    if path
        .metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() == size)
        && let Ok(mut existing) = File::open(path)
        && transfer(
            &mut existing,
            &mut std::io::sink(),
            &mut buffer,
            size,
            |_| {},
        )
        .is_ok_and(|(_, sum)| sum == digest)
    {
        progress(size);
        return Ok(());
    }
    let mut response = client
        .get(url)
        .send()
        .and_then(Response::error_for_status)
        .map_err(|err| error(err.to_string()))?;
    let parent = path.parent().expect("model asset parent");
    fs::create_dir_all(parent).map_err(|err| error(err.to_string()))?;
    let mut download =
        tempfile::NamedTempFile::new_in(parent).map_err(|err| error(err.to_string()))?;
    let (received, hash) = transfer(
        &mut response,
        &mut download,
        &mut buffer,
        size,
        &mut progress,
    )
    .map_err(|err| error(err.to_string()))?;
    if received != size || hash != digest {
        return Err(error(
            "размер или контрольная сумма файла не совпали.".into(),
        ));
    }
    download
        .persist(path)
        .map_err(|err| error(err.to_string()))?;
    Ok(())
}

fn transfer(
    from: &mut impl Read,
    to: &mut impl Write,
    buffer: &mut [u8],
    size: u64,
    mut progress: impl FnMut(u64),
) -> std::io::Result<(u64, String)> {
    let mut hash = Context::new(&SHA256);
    let mut received = 0;
    loop {
        let count = from.read(buffer)?;
        if count == 0 {
            break;
        }
        received += count as u64;
        if received > size {
            return Err(std::io::Error::other("неверный размер файла."));
        }
        to.write_all(&buffer[..count])?;
        hash.update(&buffer[..count]);
        progress(received);
    }
    let digest = hash
        .finish()
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((received, digest))
}
