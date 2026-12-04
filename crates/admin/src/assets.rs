//! Embedded Admin Console assets. Nothing is loaded from a third-party origin.

/// One file served under `/admin`.
pub struct Asset {
    pub path: &'static str,
    pub content_type: &'static str,
    pub bytes: &'static [u8],
}

pub static ASSETS: &[Asset] = &[
    Asset {
        path: "/admin",
        content_type: "text/html; charset=utf-8",
        bytes: include_bytes!("../../../web/admin/index.html"),
    },
    Asset {
        path: "/admin/",
        content_type: "text/html; charset=utf-8",
        bytes: include_bytes!("../../../web/admin/index.html"),
    },
    Asset {
        path: "/admin/app.css",
        content_type: "text/css; charset=utf-8",
        bytes: include_bytes!("../../../web/admin/app.css"),
    },
    Asset {
        path: "/admin/app.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../../../web/admin/app.js"),
    },
];

pub fn asset(path: &str) -> Option<&'static Asset> {
    ASSETS.iter().find(|asset| asset.path == path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_the_three_console_files_and_nothing_else() {
        assert!(asset("/admin").is_some());
        assert!(asset("/admin/").is_some());
        assert!(asset("/admin/app.css").is_some());
        assert!(asset("/admin/app.js").is_some());
        assert!(asset("/admin/embed.go").is_none());
        assert!(asset("/admin/app.js.map").is_none());
    }

    #[test]
    fn assets_are_nonempty_and_typed() {
        for asset in ASSETS {
            assert!(!asset.bytes.is_empty(), "{}", asset.path);
        }
        let index = asset("/admin").unwrap();
        assert!(String::from_utf8_lossy(index.bytes).contains("/admin/app.js"));
    }
}
