// Shared by source inclusion. Keep this std-only file and the Continuum copy
// identical. The caller and mount view are trusted, as in ai-mask-prefix.
use std::io;

pub const LAUNCHER: &str = "/usr/local/lib/ai-footing/ai-masked";

#[cfg(target_os = "linux")]
fn expected_owner() -> Option<u32> {
    let users = std::fs::read_to_string("/proc/self/uid_map").ok()?;
    let groups = std::fs::read_to_string("/proc/self/gid_map").ok()?;
    let uid_map: Vec<_> = users.split_whitespace().collect();
    let gid_map: Vec<_> = groups.split_whitespace().collect();
    let host = ["0", "0", "4294967295"];
    if uid_map == host && gid_map == host {
        return Some(0);
    }

    // Like id -u and id -g, take the effective ID (second of four).
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let effective = |key| {
        let mut rows = status.lines().filter_map(|row| row.strip_prefix(key));
        let fields: Vec<_> = rows.next()?.split_whitespace().collect();
        if rows.next().is_some() || fields.len() != 4 {
            return None;
        }
        let id = fields[1].parse::<u32>().ok()?;
        (id != 0 && id != 65534 && id.to_string() == fields[1]).then_some(fields[1])
    };
    let uid = effective("Uid:")?;
    let gid = effective("Gid:")?;
    // All unmapped owners look alike. Only the host installer verifies root.
    (uid_map == [uid, uid, "1"] && gid_map == [gid, gid, "1"]).then_some(65534)
}

#[cfg(target_os = "linux")]
pub fn checked() -> io::Result<&'static str> {
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    let refused = |why: &str| io::Error::other(format!("{LAUNCHER}: {why}"));
    let owner =
        expected_owner().ok_or_else(|| refused("unexpected or unreadable user namespace"))?;
    let verify = if owner == 65534 {
        ". The installed file must be root-owned and verified from outside the mask"
    } else {
        ""
    };
    let path = Path::new(LAUNCHER);
    let chain: Vec<_> = path.ancestors().collect();
    for component in chain.into_iter().rev() {
        let meta = component
            .symlink_metadata()
            .map_err(|e| refused(&format!("cannot inspect {}: {e}", component.display())))?;
        let trusted = meta.uid() == owner && meta.gid() == owner;
        if component == path {
            if !trusted || meta.mode() != 0o100755 {
                return Err(refused(&format!(
                    "need {owner}:{owner} regular file 0755{verify}"
                )));
            }
        } else if !trusted || !matches!(meta.mode(), 0o40755 | 0o40555) {
            return Err(refused(&format!(
                "unsafe parent {}, need {owner}:{owner} directory 0755 or 0555{verify}",
                component.display()
            )));
        }
    }
    Ok(LAUNCHER)
}

#[cfg(not(target_os = "linux"))]
pub fn checked() -> io::Result<&'static str> {
    Err(io::Error::new(io::ErrorKind::Unsupported, LAUNCHER))
}
