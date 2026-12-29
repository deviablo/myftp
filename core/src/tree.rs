use crate::path::{self, join};
use crate::{Entry, Error, Kind, Progress, Remote, Result};

/// Deletes something from a listing of `folder`, with everything in it. Links are deleted, never what they point to.
///
/// `progress` counts what is gone so far.
pub async fn remove_tree(remote: &mut dyn Remote, folder: &str, entry: &Entry, progress: &Progress) -> Result<()> {
    if !path::is_safe_name(&entry.name) {
        return Err(Error::BadName);
    }
    let mut gone = 0;
    let mut pile = Vec::new();
    let top = join(folder, &entry.name);
    if is_folder(entry) {
        pile.push((top, false));
    } else {
        remote.remove_file(&top).await?;
        progress.set(1);
    }
    // `true` once the content is on the pile above the folder itself.
    while let Some((current, emptied)) = pile.pop() {
        if progress.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if emptied {
            remote.remove_folder(&current).await?;
        }
        if emptied || !remote.remove_unless_folder(&current).await? {
            gone += 1;
            progress.set(gone);
            continue;
        }
        let entries = remote.list(&current).await?;
        pile.push((current.clone(), true));
        for entry in entries {
            if progress.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let path = join(&current, &entry.name);
            if is_folder(&entry) {
                pile.push((path, false));
            } else {
                remote.remove_file(&path).await?;
                gone += 1;
                progress.set(gone);
            }
        }
    }
    Ok(())
}

fn is_folder(entry: &Entry) -> bool {
    entry.kind == Kind::Folder && entry.link.is_none()
}
