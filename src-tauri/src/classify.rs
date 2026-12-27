pub struct TextClassification {
    pub format: String,
    pub category: String,
    pub color: Option<String>,
    pub file_path: Option<String>,
}

const MAX_PATH_CANDIDATE_LEN: usize = 1024;
const MAX_URL_CANDIDATE_LEN: usize = 4096;

pub fn classify_text(input: &str) -> TextClassification {
    let trimmed = input.trim();
    if let Some(color) = detect_color(trimmed) {
        return TextClassification {
            format: "color".to_string(),
            category: "text".to_string(),
            color: Some(color),
            file_path: None,
        };
    }

    if looks_like_file_path(trimmed) {
        // UNC 路径（\\server\share）绝不调用 is_dir()：Windows 下会触发对外 SMB/WebDAV
        // 请求，导致 NTLMv2 凭据外泄以及网络不通时 15~45 秒同步卡死。
        let category = if is_unc_path(trimmed) {
            "file"
        } else if std::path::Path::new(trimmed).is_dir() {
            "folder"
        } else {
            "file"
        };
        return TextClassification {
            format: "file".to_string(),
            category: category.to_string(),
            color: None,
            file_path: Some(trimmed.to_string()),
        };
    }

    if looks_like_url(trimmed) {
        return TextClassification {
            format: "text".to_string(),
            category: "link".to_string(),
            color: None,
            file_path: None,
        };
    }

    TextClassification {
        format: "text".to_string(),
        category: "text".to_string(),
        color: None,
        file_path: None,
    }
}

pub fn is_unc_path(text: &str) -> bool {
    text.trim().starts_with("\\\\")
}

pub fn looks_like_url(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_URL_CANDIDATE_LEN
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_whitespace)
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.")
}

pub fn looks_like_file_path(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_PATH_CANDIDATE_LEN
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed.contains('\0')
    {
        return false;
    }

    // Windows UNC 路径：\\server\share...
    if let Some(rest) = trimmed.strip_prefix("\\\\") {
        let mut parts = rest.split('\\');
        let host = parts.next().unwrap_or("");
        let share = parts.next().unwrap_or("");
        return !host.is_empty() && !share.is_empty();
    }

    // Windows 盘符路径：C:\... 或 C:/...
    if trimmed.len() >= 3 {
        let bytes = trimmed.as_bytes();
        if bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/')
        {
            return true;
        }
    }

    // POSIX 绝对路径：排除 // 注释、/* 块注释、裸 "/" 及常见 API 相对路径误判（Windows 下不按 POSIX 路径判）
    #[cfg(not(target_os = "windows"))]
    {
        if trimmed.starts_with('/')
            && trimmed.len() > 1
            && !trimmed.starts_with("//")
            && !trimmed.starts_with("/*")
        {
            return true;
        }
    }

    false
}

pub fn detect_color(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let hex = trimmed.strip_prefix('#')?;
    let len = hex.len();
    if len != 3 && len != 4 && len != 6 && len != 8 {
        return None;
    }
    if hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Some(trimmed.to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_code_comments_and_multiline_as_paths() {
        assert!(!looks_like_file_path("// comment"));
        assert!(!looks_like_file_path("/* block comment */"));
        assert!(!looks_like_file_path("1:/not-a-drive"));
        assert!(!looks_like_file_path("C:\\a\\b\nC:\\c\\d"));
        assert!(!looks_like_file_path("\\\\onlyhost"));
        assert!(looks_like_file_path("C:\\Users\\demo\\file.txt"));
        assert!(looks_like_file_path("\\\\fileserver\\share\\doc.pdf"));
    }

    #[test]
    fn unc_path_classified_without_blocking_is_dir() {
        let res = classify_text("\\\\nonexistent.invalid\\share\\secret.txt");
        assert_eq!(res.format, "file");
        assert_eq!(res.category, "file");
        assert_eq!(
            res.file_path.as_deref(),
            Some("\\\\nonexistent.invalid\\share\\secret.txt")
        );
    }

    #[test]
    fn classifies_urls_and_colors() {
        let url = classify_text("https://github.com/LanjianNUll/xpaste");
        assert_eq!(url.format, "text");
        assert_eq!(url.category, "link");

        // 多行或含空格的文本不应被当作单个链接
        let multi = classify_text("https://example.com\nsecond line");
        assert_eq!(multi.category, "text");

        let color = classify_text("  #0078d4  ");
        assert_eq!(color.format, "color");
        assert_eq!(color.color.as_deref(), Some("#0078d4"));
    }
}
