//! Streaming executable downloads with representation-bound resume and static inspection.
use crate::{
    update_file,
    update_task::{FileUpdateTask, TransferPhase, TransferStore, UpdateOrigin, UpdateProxy},
    updater::AppVersion,
    updater_client::{self, HttpResponse, RequestControl},
};
use std::os::windows::fs::MetadataExt;
use std::{
    fs,
    io::Write,
    os::windows::fs::OpenOptionsExt,
    sync::mpsc::Sender,
    time::{Duration, Instant},
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_SHARE_READ};

pub(crate) fn run(
    mut task: FileUpdateTask,
    store: TransferStore,
    proxy: UpdateProxy,
    installed: String,
    control: RequestControl,
    sender: Sender<FileUpdateTask>,
) {
    let outcome = download(&mut task, &store, &proxy, &installed, &control, &sender);
    if let Err(error) = outcome {
        task.phase = if control.cancelled() {
            TransferPhase::Paused
        } else {
            TransferPhase::Failed
        };
        task.error = (!control.cancelled()).then_some(error);
    }
    let _ = store.save(&task);
    let _ = sender.send(task);
}

fn download(
    task: &mut FileUpdateTask,
    store: &TransferStore,
    proxy: &UpdateProxy,
    installed: &str,
    control: &RequestControl,
    sender: &Sender<FileUpdateTask>,
) -> Result<(), String> {
    task.validate()?;
    control.check()?;
    if let UpdateOrigin::Manifest {
        source_url,
        version,
        distribution,
        package_url,
        official,
    } = &task.origin
    {
        let manifest = updater_client::fetch_manifest_with_proxy(source_url, proxy, control)?;
        if &manifest.version != version
            || AppVersion::parse(version)? <= AppVersion::parse(installed)?
        {
            return Err("the official release changed; check for updates again".into());
        }
        let package = manifest
            .packages
            .iter()
            .find(|p| p.distribution == *distribution)
            .ok_or("this update source does not offer the package for this installation")?;
        if *official && package.url != *package_url {
            return Err("the official release package URL changed; check for updates again".into());
        }
        task.request_url = Some(package_url.clone());
        task.expected_sha256 = Some(package.sha256.clone());
        task.expected_size = Some(package.size);
        task.expected_version = Some(version.clone());
    }
    let path = store.file_path(&task.id)?;
    let directory = path.parent().unwrap();
    fs::create_dir_all(directory).map_err(|e| format!("create update cache: {e}"))?;
    for ancestor in directory.ancestors().take(3) {
        if fs::symlink_metadata(ancestor)
            .map_err(|e| e.to_string())?
            .file_attributes()
            & FILE_ATTRIBUTE_REPARSE_POINT.0
            != 0
        {
            return Err("update cache cannot contain links or junctions".into());
        }
    }
    let existing = match fs::symlink_metadata(&path) {
        Ok(info) => {
            if !info.is_file() || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                return Err("invalid cached update file".into());
            }
            info.len()
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => return Err(format!("inspect update cache: {error}")),
    };
    let mut offset = if strong_etag(task.etag.as_deref()).is_some()
        && existing <= update_file::MAX_EXECUTABLE_BYTES
        && task.total.is_none_or(|total| existing <= total)
    {
        existing
    } else {
        0
    };
    let request_url = task
        .request_url
        .as_ref()
        .ok_or("update file URL is missing")?
        .clone();
    let mut response = None;
    for _ in 0..2 {
        let range = format!("bytes={offset}-");
        let etag = task.etag.clone().unwrap_or_default();
        let headers = if offset > 0 {
            vec![("Range", range.as_str()), ("If-Range", etag.as_str())]
        } else {
            vec![]
        };
        let candidate = HttpResponse::get(&request_url, proxy, &headers, control)?;
        let returned_etag = candidate.header("ETag")?;
        if offset > 0
            && (candidate.status == 416
                || candidate.status == 206
                    && (strong_etag(returned_etag.as_deref()) != strong_etag(task.etag.as_deref())
                        || task.final_url.as_ref() != Some(&candidate.final_url)))
        {
            offset = 0;
            task.etag = None;
            continue;
        }
        response = Some(candidate);
        break;
    }
    let response = response.ok_or("cannot safely resume this download; start again")?;
    let length = response
        .header("Content-Length")?
        .map(|s| {
            s.parse::<u64>()
                .map_err(|_| "invalid download Content-Length".to_owned())
        })
        .transpose()?;
    let content_range = response.header("Content-Range")?;
    let plan = resume_plan(response.status, offset, length, content_range.as_deref())?;
    offset = plan.offset;
    if plan
        .total
        .is_some_and(|s| s > update_file::MAX_EXECUTABLE_BYTES)
    {
        return Err("update executable exceeds the 256 MiB limit".into());
    }
    if task
        .expected_size
        .zip(plan.total)
        .is_some_and(|(expected, actual)| expected != actual)
    {
        return Err("download size differs from the official manifest".into());
    }
    task.phase = TransferPhase::Downloading;
    task.error = None;
    task.inspected = None;
    task.downloaded = offset;
    task.total = plan.total;
    task.etag = strong_etag(response.header("ETag")?.as_deref()).map(str::to_owned);
    task.final_url = Some(response.final_url.clone());
    store.save(task)?;
    let _ = sender.send(task.clone());
    let mut options = fs::OpenOptions::new();
    options.write(true).share_mode(FILE_SHARE_READ.0);
    if offset == 0 {
        options.create(true).truncate(true);
    } else {
        options.append(true);
    }
    let mut file = options
        .open(&path)
        .map_err(|e| format!("write update cache: {e}"))?;
    let mut buffer = [0u8; 64 * 1024];
    let mut published = Instant::now();
    let mut received = 0u64;
    loop {
        let count = response.read(&mut buffer, control)?;
        if count == 0 {
            break;
        }
        let next = task
            .downloaded
            .checked_add(count as u64)
            .ok_or("download length overflow")?;
        if next > update_file::MAX_EXECUTABLE_BYTES || task.total.is_some_and(|total| next > total)
        {
            return Err("download exceeds its declared or permitted size".into());
        }
        file.write_all(&buffer[..count])
            .map_err(|e| format!("write update bytes: {e}"))?;
        task.downloaded = next;
        received += count as u64;
        if published.elapsed() >= Duration::from_millis(250) {
            store.save(task)?;
            let _ = sender.send(task.clone());
            published = Instant::now();
        }
    }
    file.sync_all()
        .map_err(|e| format!("flush update file: {e}"))?;
    drop(file);
    if length.is_some_and(|size| received != size)
        || task.total.is_some_and(|size| task.downloaded != size)
    {
        return Err("download was interrupted before the complete file arrived".into());
    }
    control.check()?;
    task.total = Some(task.downloaded);
    task.phase = TransferPhase::Inspecting;
    store.save(task)?;
    let _ = sender.send(task.clone());
    let inspected = update_file::inspect_upgrade(&path, installed)?;
    if task
        .expected_size
        .is_some_and(|size| inspected.size != size)
        || task
            .expected_sha256
            .as_ref()
            .is_some_and(|hash| !hash.eq_ignore_ascii_case(&inspected.sha256))
        || task
            .expected_version
            .as_ref()
            .is_some_and(|version| version != &inspected.version)
    {
        task.etag = None;
        return Err("downloaded file does not match the official version, size or SHA256".into());
    }
    control.check()?;
    task.inspected = Some(inspected);
    task.phase = TransferPhase::Ready;
    task.error = None;
    store.save(task)?;
    Ok(())
}

fn strong_etag(value: Option<&str>) -> Option<&str> {
    value.filter(|s| {
        s.len() >= 2
            && s.len() <= 512
            && s.starts_with('"')
            && s.ends_with('"')
            && s.as_bytes()[1..s.len() - 1]
                .iter()
                .all(|b| *b >= 0x21 && *b != b'"' && *b != 0x7f)
    })
}
struct ResumePlan {
    offset: u64,
    total: Option<u64>,
}
fn resume_plan(
    status: u32,
    offset: u64,
    content_length: Option<u64>,
    range: Option<&str>,
) -> Result<ResumePlan, String> {
    if status == 200 {
        return Ok(ResumePlan {
            offset: 0,
            total: content_length,
        });
    }
    if status != 206 || offset == 0 {
        return Err(format!(
            "download request returned unexpected HTTP status {status}"
        ));
    }
    let range = range
        .and_then(|s| s.strip_prefix("bytes "))
        .ok_or("partial download is missing Content-Range")?;
    let (indices, total) = range
        .split_once('/')
        .ok_or("invalid download Content-Range")?;
    let (start, end) = indices
        .split_once('-')
        .ok_or("invalid download Content-Range")?;
    let number = |s: &str| {
        s.parse::<u64>()
            .map_err(|_| "invalid download byte range".to_owned())
    };
    let (start, end, total) = (number(start)?, number(end)?, number(total)?);
    if start != offset
        || end < start
        || end >= total
        || total > update_file::MAX_EXECUTABLE_BYTES
        || content_length.is_some_and(|length| length != end - start + 1)
    {
        return Err("resumed download range does not match the cached file".into());
    }
    Ok(ResumePlan {
        offset,
        total: Some(total),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn complete_response_restarts_instead_of_appending() {
        let plan = resume_plan(200, 17, Some(100), None).unwrap();
        assert_eq!(plan.offset, 0);
        assert_eq!(plan.total, Some(100));
    }
    #[test]
    fn partial_responses_require_matching_offsets_and_lengths() {
        let plan = resume_plan(206, 10, Some(90), Some("bytes 10-99/100")).unwrap();
        assert_eq!(plan.offset, 10);
        assert_eq!(plan.total, Some(100));
        for (offset, length, header) in [
            (0, Some(100), Some("bytes 0-99/100")),
            (10, Some(89), Some("bytes 10-99/100")),
            (10, None, None),
            (10, None, Some("bytes 11-99/100")),
            (10, None, Some("bytes 10-100/100")),
            (10, None, Some("bytes 10-99/*")),
        ] {
            assert!(resume_plan(206, offset, length, header).is_err());
        }
        assert!(resume_plan(416, 10, None, None).is_err());
    }
    #[test]
    fn only_strong_bounded_etags_can_identify_resume_data() {
        assert_eq!(strong_etag(Some("\"version-2\"")), Some("\"version-2\""));
        for value in [
            None,
            Some("W/\"v1\""),
            Some("bad"),
            Some("\"newline\r\n\""),
            Some("\"interior\"quote\""),
        ] {
            assert!(strong_etag(value).is_none());
        }
    }
}
