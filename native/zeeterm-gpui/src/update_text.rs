//! 更新器错误的界面文案。
//!
//! `zeeterm-update` 里的 `UpdateError` / `InstallError` / `SignatureProblem` 本来就是类型，界面按类型和
//! 当前语言出词；它们的中文 `Display` 留给日志和测试。文件路径、版本号、签名库给的英文原文作为参数
//! 原样带上。

use zeeterm_update::install::InstallError;
use zeeterm_update::linux::{IoStep, TarError};
use zeeterm_update::portable::{PortableError, PortableStep};
use zeeterm_update::{SignatureProblem, UpdateError};

use crate::i18n::{Lang, Msg, current};

#[derive(Clone, Copy, Debug)]
enum UpdateTextMsg {
    Json,
    BadVersion,
    NoPlatform,
    MissingSignature,
    Base64,
    Signature,
    MissingSignedVersion,
    SignedVersionMismatch,
    MissingSignedFile,
    SignedFileMismatch,
    ProblemMismatch,
    ProblemWrongKey,
    ProblemBadEncoding,
    ProblemUnsupportedAlgorithm,
    ProblemHttpsRequired,
    ProblemControlCharacters,
    ProblemNoExpectedFileName,
    EmptyVersion,
    MissingInstaller,
    NotAFile,
    NotExe,
    NotLinuxPackage,
    WrongLinuxArchitecture,
    CannotVerifyArchitecture,
    NotZip,
    OutsideCache,
    Path,
    Unreadable,
    HashMismatch,
    TarNotWritable,
    TarExtractFailed,
    TarUnsafeEntry,
    TarMissingFile,
    TarNotRegular,
    TarWrongVersion,
    TarWrongArchitecture,
    TarWrongTopDirectory,
    TarProbeFailed,
    TarIoPrepare,
    TarIoBackup,
    TarIoReplace,
    TarIoMetadata,
    PortableNotWritable,
    PortableBadArchive,
    PortableBadFile,
    PortableIoExtract,
    PortableIoClearOld,
    PortableIoBackup,
    PortableIoReplace,
    PortableRestored,
}

impl Msg for UpdateTextMsg {
    fn zh(&self) -> &'static str {
        match self {
            Self::Json => "更新说明格式错误：{err}",
            Self::BadVersion => "版本号不合法：{version}",
            Self::NoPlatform => "没有适用于当前平台的安装包",
            Self::MissingSignature => "安装包缺少签名",
            Self::Base64 => "签名编码错误：{err}",
            Self::Signature => "签名校验未通过：{problem}",
            Self::MissingSignedVersion => "签名里没有版本号，拒绝安装",
            Self::SignedVersionMismatch => "签名版本 {signed} 与公告版本 {announced} 不一致",
            Self::MissingSignedFile => "签名里没有安装包文件名，拒绝安装",
            Self::SignedFileMismatch => "签名的文件名 {signed} 与期望的文件名 {expected} 不一致",
            Self::ProblemMismatch => "安装包内容与签名对不上（文件可能被改动过，或下载不完整）",
            Self::ProblemWrongKey => "签名不是用 ZeeTerm 的更新密钥签的",
            Self::ProblemBadEncoding => "签名或公钥的格式不对",
            Self::ProblemUnsupportedAlgorithm => "不支持的签名算法",
            Self::ProblemHttpsRequired => "安装包地址必须是 https：{url}",
            Self::ProblemControlCharacters => "安装包文件名里有控制字符",
            Self::ProblemNoExpectedFileName => "下载地址里取不出安装包文件名，无法核对签名",
            Self::EmptyVersion => "安装包版本为空",
            Self::MissingInstaller => "安装包不存在",
            Self::NotAFile => "安装包不是文件",
            Self::NotExe => "安装包不是 .exe",
            Self::NotLinuxPackage => "安装包不是 .deb / .tar.gz",
            Self::WrongLinuxArchitecture => "安装包架构与本机不一致，拒绝安装",
            Self::CannotVerifyArchitecture => "读不出安装包的架构信息，拒绝自动安装",
            Self::NotZip => "更新包不是 .zip",
            Self::OutsideCache => "安装包不在更新缓存目录内，拒绝执行",
            Self::Path => "安装包路径无法解析：{err}",
            Self::Unreadable => "读取安装包失败：{err}",
            Self::HashMismatch => "安装包内容与验签时不一致",
            Self::TarNotWritable => "程序所在目录不可写：{err}",
            Self::TarExtractFailed => "解压失败：{err}",
            Self::TarUnsafeEntry => "压缩包里有不安全的条目：{name}",
            Self::TarMissingFile => "压缩包里没有 {name}",
            Self::TarNotRegular => "{name} 不是普通文件，或者是空的",
            Self::TarWrongVersion => "新程序报告的版本是“{found}”，期望“{expected}”",
            Self::TarWrongArchitecture => "{name} 不是本机架构的 ELF 程序",
            Self::TarWrongTopDirectory => "压缩包的顶层目录是“{found}”，期望“{expected}”",
            Self::TarProbeFailed => "新程序没能运行：{err}",
            Self::TarIoPrepare => "准备新文件失败：{err}",
            Self::TarIoBackup => "备份旧文件失败：{err}",
            Self::TarIoReplace => "替换程序文件失败（已恢复成旧版本）：{err}",
            Self::TarIoMetadata => "更新安装清单失败：{err}",
            Self::PortableNotWritable => "程序所在目录不可写：{err}",
            Self::PortableBadArchive => "压缩包损坏或格式不对：{err}",
            Self::PortableBadFile => "{name} 是空的、不是 Windows 程序，或者大得不正常",
            Self::PortableIoExtract => "解开新文件失败：{err}",
            Self::PortableIoClearOld => "清理上次留下的旧文件失败：{err}",
            Self::PortableIoBackup => "备份旧文件失败：{err}",
            Self::PortableIoReplace => "替换程序文件失败：{err}",
            Self::PortableRestored => "（已恢复成旧版本）",
        }
    }

    fn en(&self) -> &'static str {
        match self {
            Self::Json => "The update notes are malformed: {err}",
            Self::BadVersion => "Invalid version number: {version}",
            Self::NoPlatform => "There is no installer for this platform",
            Self::MissingSignature => "The installer has no signature",
            Self::Base64 => "The signature encoding is invalid: {err}",
            Self::Signature => "Signature check failed: {problem}",
            Self::MissingSignedVersion => {
                "The signature carries no version, so installation is refused"
            }
            Self::SignedVersionMismatch => {
                "The signed version {signed} does not match the announced version {announced}"
            }
            Self::MissingSignedFile => {
                "The signature carries no installer file name, so installation is refused"
            }
            Self::SignedFileMismatch => {
                "The signed file name {signed} does not match the expected file name {expected}"
            }
            Self::ProblemMismatch => {
                "The installer does not match its signature (the file may have been altered, or the download is incomplete)"
            }
            Self::ProblemWrongKey => "The signature was not made with ZeeTerm's update key",
            Self::ProblemBadEncoding => "The signature or public key format is invalid",
            Self::ProblemUnsupportedAlgorithm => "Unsupported signature algorithm",
            Self::ProblemHttpsRequired => "The installer URL must be https: {url}",
            Self::ProblemControlCharacters => "The installer file name contains control characters",
            Self::ProblemNoExpectedFileName => {
                "The download address has no installer file name to check the signature against"
            }
            Self::EmptyVersion => "The installer version is empty",
            Self::MissingInstaller => "The installer does not exist",
            Self::NotAFile => "The installer is not a file",
            Self::NotExe => "The installer is not an .exe",
            Self::NotLinuxPackage => "The installer is not a .deb or .tar.gz file",
            Self::WrongLinuxArchitecture => {
                "The installer architecture does not match this computer, so it will not be installed"
            }
            Self::CannotVerifyArchitecture => {
                "The installer architecture could not be verified, so it will not be installed automatically"
            }
            Self::NotZip => "The update package is not a .zip file",
            Self::OutsideCache => {
                "The installer is outside the update cache folder, so it will not be run"
            }
            Self::Path => "Cannot resolve the installer path: {err}",
            Self::Unreadable => "Failed to read the installer: {err}",
            Self::HashMismatch => "The installer contents differ from what was verified",
            Self::TarNotWritable => "The folder ZeeTerm runs from is not writable: {err}",
            Self::TarExtractFailed => "Could not extract the archive: {err}",
            Self::TarUnsafeEntry => "The archive contains an unsafe entry: {name}",
            Self::TarMissingFile => "The archive does not contain {name}",
            Self::TarNotRegular => "{name} is not a regular file, or it is empty",
            Self::TarWrongVersion => {
                "The new program reports version \"{found}\" instead of \"{expected}\""
            }
            Self::TarWrongArchitecture => "{name} is not an ELF program for this architecture",
            Self::TarWrongTopDirectory => {
                "The archive's top-level folder is \"{found}\" instead of \"{expected}\""
            }
            Self::TarProbeFailed => "The new program could not be run: {err}",
            Self::TarIoPrepare => "Could not prepare the new files: {err}",
            Self::TarIoBackup => "Could not back up the old files: {err}",
            Self::TarIoReplace => {
                "Could not replace the program files (the old version was restored): {err}"
            }
            Self::TarIoMetadata => "Could not update the install record: {err}",
            Self::PortableNotWritable => "The folder ZeeTerm runs from is not writable: {err}",
            Self::PortableBadArchive => "The archive is damaged or in an unsupported format: {err}",
            Self::PortableBadFile => {
                "{name} is empty, is not a Windows program, or is abnormally large"
            }
            Self::PortableIoExtract => "Could not unpack the new files: {err}",
            Self::PortableIoClearOld => {
                "Could not clear the old files left by the last update: {err}"
            }
            Self::PortableIoBackup => "Could not back up the old files: {err}",
            Self::PortableIoReplace => "Could not replace the program files: {err}",
            Self::PortableRestored => " (the old version was restored)",
        }
    }

    fn id(&self) -> &'static str {
        match self {
            Self::Json => "Catatan pembaruan cacat bentuk: {err}",
            Self::BadVersion => "Nomor versi tidak valid: {version}",
            Self::NoPlatform => "Tidak ada installer untuk platform ini",
            Self::MissingSignature => "Installer tidak memiliki tanda tangan",
            Self::Base64 => "Encoding tanda tangan tidak valid: {err}",
            Self::Signature => "Pemeriksaan tanda tangan gagal: {problem}",
            Self::MissingSignedVersion => {
                "Tanda tangan tidak membawa versi, jadi instalasi ditolak"
            }
            Self::SignedVersionMismatch => {
                "Versi bertanda tangan {signed} tidak cocok dengan versi yang diumumkan {announced}"
            }
            Self::MissingSignedFile => {
                "Tanda tangan tidak membawa nama berkas installer, jadi instalasi ditolak"
            }
            Self::SignedFileMismatch => {
                "Nama berkas bertanda tangan {signed} tidak cocok dengan nama berkas yang diharapkan {expected}"
            }
            Self::ProblemMismatch => {
                "Installer tidak cocok dengan tanda tangannya (berkas mungkin diubah, atau unduhan tidak lengkap)"
            }
            Self::ProblemWrongKey => "Tanda tangan tidak dibuat dengan kunci pembaruan ZeeTerm",
            Self::ProblemBadEncoding => "Format tanda tangan atau kunci publik tidak valid",
            Self::ProblemUnsupportedAlgorithm => "Algoritma tanda tangan tidak didukung",
            Self::ProblemHttpsRequired => "URL installer harus https: {url}",
            Self::ProblemControlCharacters => "Nama berkas installer berisi karakter kontrol",
            Self::ProblemNoExpectedFileName => {
                "Alamat unduhan tidak memiliki nama berkas installer untuk memeriksa tanda tangannya"
            }
            Self::EmptyVersion => "Versi installer kosong",
            Self::MissingInstaller => "Installer tidak ada",
            Self::NotAFile => "Installer bukan berkas",
            Self::NotExe => "Installer bukan .exe",
            Self::NotLinuxPackage => "Installer bukan berkas .deb atau .tar.gz",
            Self::WrongLinuxArchitecture => {
                "Arsitektur installer tidak cocok dengan komputer ini, jadi tidak akan dipasang"
            }
            Self::CannotVerifyArchitecture => {
                "Arsitektur installer tidak dapat diverifikasi, jadi tidak akan dipasang otomatis"
            }
            Self::NotZip => "Paket pembaruan bukan berkas .zip",
            Self::OutsideCache => {
                "Installer di luar folder cache pembaruan, jadi tidak akan dijalankan"
            }
            Self::Path => "Tidak dapat menyelesaikan path installer: {err}",
            Self::Unreadable => "Gagal membaca installer: {err}",
            Self::HashMismatch => "Isi installer berbeda dari yang diverifikasi",
            Self::TarNotWritable => "Folder tempat ZeeTerm berjalan tidak dapat ditulis: {err}",
            Self::TarExtractFailed => "Tidak dapat mengekstrak arsip: {err}",
            Self::TarUnsafeEntry => "Arsip berisi entri tidak aman: {name}",
            Self::TarMissingFile => "Arsip tidak berisi {name}",
            Self::TarNotRegular => "{name} bukan berkas biasa, atau kosong",
            Self::TarWrongVersion => {
                "Program baru melaporkan versi \"{found}\" bukan \"{expected}\""
            }
            Self::TarWrongArchitecture => "{name} bukan program ELF untuk arsitektur ini",
            Self::TarWrongTopDirectory => {
                "Folder tingkat atas arsip adalah \"{found}\" bukan \"{expected}\""
            }
            Self::TarProbeFailed => "Program baru tidak dapat dijalankan: {err}",
            Self::TarIoPrepare => "Tidak dapat menyiapkan berkas baru: {err}",
            Self::TarIoBackup => "Tidak dapat mencadangkan berkas lama: {err}",
            Self::TarIoReplace => {
                "Tidak dapat mengganti berkas program (versi lama dipulihkan): {err}"
            }
            Self::TarIoMetadata => "Tidak dapat memperbarui catatan instalasi: {err}",
            Self::PortableNotWritable => {
                "Folder tempat ZeeTerm berjalan tidak dapat ditulis: {err}"
            }
            Self::PortableBadArchive => "Arsip rusak atau berformat tidak didukung: {err}",
            Self::PortableBadFile => "{name} kosong, bukan program Windows, atau besar abnormal",
            Self::PortableIoExtract => "Tidak dapat membongkar berkas baru: {err}",
            Self::PortableIoClearOld => {
                "Tidak dapat membersihkan berkas lama sisa pembaruan terakhir: {err}"
            }
            Self::PortableIoBackup => "Tidak dapat mencadangkan berkas lama: {err}",
            Self::PortableIoReplace => "Tidak dapat mengganti berkas program: {err}",
            Self::PortableRestored => " (versi lama dipulihkan)",
        }
    }
}

fn fill(lang: Lang, msg: UpdateTextMsg, params: &[(&str, &str)]) -> String {
    let mut text = match lang {
        Lang::Zh => msg.zh(),
        Lang::En => msg.en(),
        Lang::Id => msg.id(),
    }
    .to_owned();
    for (name, value) in params {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

fn problem_in(lang: Lang, problem: &SignatureProblem) -> String {
    let plain = |msg: UpdateTextMsg| fill(lang, msg, &[]);
    match problem {
        SignatureProblem::Mismatch => plain(UpdateTextMsg::ProblemMismatch),
        SignatureProblem::WrongKey => plain(UpdateTextMsg::ProblemWrongKey),
        SignatureProblem::BadEncoding => plain(UpdateTextMsg::ProblemBadEncoding),
        SignatureProblem::UnsupportedAlgorithm => plain(UpdateTextMsg::ProblemUnsupportedAlgorithm),
        SignatureProblem::HttpsRequired { url } => {
            fill(lang, UpdateTextMsg::ProblemHttpsRequired, &[("url", url)])
        }
        SignatureProblem::ControlCharacters => plain(UpdateTextMsg::ProblemControlCharacters),
        SignatureProblem::NoExpectedFileName => plain(UpdateTextMsg::ProblemNoExpectedFileName),
        // 签名库给的原文（英文），原样显示。
        SignatureProblem::Other(text) => text.clone(),
    }
}

/// 更新清单 / 验签的错误。
pub(crate) fn update_error(err: &UpdateError) -> String {
    update_error_in(current(), err)
}

pub(crate) fn update_error_in(lang: Lang, err: &UpdateError) -> String {
    let plain = |msg: UpdateTextMsg| fill(lang, msg, &[]);
    match err {
        UpdateError::Json(inner) => fill(lang, UpdateTextMsg::Json, &[("err", &inner.to_string())]),
        UpdateError::BadVersion(version) => {
            fill(lang, UpdateTextMsg::BadVersion, &[("version", version)])
        }
        UpdateError::NoPlatform => plain(UpdateTextMsg::NoPlatform),
        UpdateError::MissingSignature => plain(UpdateTextMsg::MissingSignature),
        UpdateError::Base64(inner) => fill(lang, UpdateTextMsg::Base64, &[("err", inner)]),
        UpdateError::Signature(problem) => fill(
            lang,
            UpdateTextMsg::Signature,
            &[("problem", &problem_in(lang, problem))],
        ),
        UpdateError::MissingSignedVersion => plain(UpdateTextMsg::MissingSignedVersion),
        UpdateError::SignedVersionMismatch { signed, announced } => fill(
            lang,
            UpdateTextMsg::SignedVersionMismatch,
            &[("signed", signed), ("announced", announced)],
        ),
        UpdateError::MissingSignedFile => plain(UpdateTextMsg::MissingSignedFile),
        UpdateError::SignedFileMismatch { signed, expected } => fill(
            lang,
            UpdateTextMsg::SignedFileMismatch,
            &[("signed", signed), ("expected", expected)],
        ),
    }
}

/// 安装计划 / 复验的错误。
pub(crate) fn install_error(err: &InstallError) -> String {
    install_error_in(current(), err)
}

pub(crate) fn install_error_in(lang: Lang, err: &InstallError) -> String {
    let plain = |msg: UpdateTextMsg| fill(lang, msg, &[]);
    match err {
        InstallError::EmptyVersion => plain(UpdateTextMsg::EmptyVersion),
        InstallError::MissingInstaller => plain(UpdateTextMsg::MissingInstaller),
        InstallError::NotAFile => plain(UpdateTextMsg::NotAFile),
        InstallError::NotExe => plain(UpdateTextMsg::NotExe),
        InstallError::NotLinuxPackage => plain(UpdateTextMsg::NotLinuxPackage),
        InstallError::WrongLinuxArchitecture => plain(UpdateTextMsg::WrongLinuxArchitecture),
        InstallError::CannotVerifyArchitecture => plain(UpdateTextMsg::CannotVerifyArchitecture),
        InstallError::NotZip => plain(UpdateTextMsg::NotZip),
        InstallError::OutsideCache => plain(UpdateTextMsg::OutsideCache),
        InstallError::Path(inner) => fill(lang, UpdateTextMsg::Path, &[("err", inner)]),
        InstallError::Unreadable(inner) => fill(lang, UpdateTextMsg::Unreadable, &[("err", inner)]),
        InstallError::HashMismatch => plain(UpdateTextMsg::HashMismatch),
    }
}

/// tar.gz 更新（解压、校验、替换）的错误。
pub(crate) fn tar_error(err: &TarError) -> String {
    tar_error_in(current(), err)
}

pub(crate) fn tar_error_in(lang: Lang, err: &TarError) -> String {
    match err {
        TarError::NotWritable(inner) => {
            fill(lang, UpdateTextMsg::TarNotWritable, &[("err", inner)])
        }
        TarError::ExtractFailed(inner) => {
            fill(lang, UpdateTextMsg::TarExtractFailed, &[("err", inner)])
        }
        TarError::UnsafeEntry(name) => fill(lang, UpdateTextMsg::TarUnsafeEntry, &[("name", name)]),
        TarError::MissingFile(name) => fill(lang, UpdateTextMsg::TarMissingFile, &[("name", name)]),
        TarError::NotRegular(name) => fill(lang, UpdateTextMsg::TarNotRegular, &[("name", name)]),
        TarError::WrongVersion { found, expected } => fill(
            lang,
            UpdateTextMsg::TarWrongVersion,
            &[("found", found), ("expected", expected)],
        ),
        TarError::WrongArchitecture(name) => {
            fill(lang, UpdateTextMsg::TarWrongArchitecture, &[("name", name)])
        }
        TarError::WrongTopDirectory { found, expected } => fill(
            lang,
            UpdateTextMsg::TarWrongTopDirectory,
            &[("found", found), ("expected", expected)],
        ),
        TarError::ProbeFailed(inner) => {
            fill(lang, UpdateTextMsg::TarProbeFailed, &[("err", inner)])
        }
        TarError::Io(step, inner) => {
            let msg = match step {
                IoStep::Prepare => UpdateTextMsg::TarIoPrepare,
                IoStep::Backup => UpdateTextMsg::TarIoBackup,
                IoStep::Replace => UpdateTextMsg::TarIoReplace,
                IoStep::Metadata => UpdateTextMsg::TarIoMetadata,
            };
            fill(lang, msg, &[("err", inner)])
        }
    }
}

/// 免安装版更新（解开 zip、校验、替换）的错误。
pub(crate) fn portable_error(err: &PortableError) -> String {
    portable_error_in(current(), err)
}

pub(crate) fn portable_error_in(lang: Lang, err: &PortableError) -> String {
    match err {
        PortableError::NotWritable(inner) => {
            fill(lang, UpdateTextMsg::PortableNotWritable, &[("err", inner)])
        }
        PortableError::BadArchive(inner) => {
            fill(lang, UpdateTextMsg::PortableBadArchive, &[("err", inner)])
        }
        PortableError::UnsafeEntry(name) => {
            fill(lang, UpdateTextMsg::TarUnsafeEntry, &[("name", name)])
        }
        PortableError::MissingFile(name) => {
            fill(lang, UpdateTextMsg::TarMissingFile, &[("name", name)])
        }
        PortableError::BadFile(name) => {
            fill(lang, UpdateTextMsg::PortableBadFile, &[("name", name)])
        }
        PortableError::Io {
            step,
            message,
            rolled_back,
        } => {
            let msg = match step {
                PortableStep::Extract => UpdateTextMsg::PortableIoExtract,
                PortableStep::ClearOld => UpdateTextMsg::PortableIoClearOld,
                PortableStep::Backup => UpdateTextMsg::PortableIoBackup,
                PortableStep::Replace => UpdateTextMsg::PortableIoReplace,
            };
            let mut text = fill(lang, msg, &[("err", message)]);
            if *rolled_back {
                text.push_str(&fill(lang, UpdateTextMsg::PortableRestored, &[]));
            }
            text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_errors_match_the_core_in_chinese_and_are_english_otherwise() {
        let errors = [
            PortableError::NotWritable("access is denied".into()),
            PortableError::BadArchive("invalid Zip archive".into()),
            PortableError::UnsafeEntry("../evil.exe".into()),
            PortableError::MissingFile("ZeeTerm.exe".into()),
            PortableError::BadFile("zeeterm-mcp.exe".into()),
            PortableError::Io {
                step: PortableStep::Extract,
                message: "disk full".into(),
                rolled_back: false,
            },
            PortableError::Io {
                step: PortableStep::ClearOld,
                message: "in use".into(),
                rolled_back: true,
            },
            PortableError::Io {
                step: PortableStep::Backup,
                message: "in use".into(),
                rolled_back: true,
            },
            PortableError::Io {
                step: PortableStep::Replace,
                message: "access is denied".into(),
                rolled_back: true,
            },
        ];
        for err in errors {
            assert_eq!(
                portable_error_in(Lang::Zh, &err),
                err.to_string(),
                "{err:?}"
            );
            let en = portable_error_in(Lang::En, &err);
            assert!(!has_cjk(&en), "{err:?} → {en}");
        }
    }

    fn has_cjk(text: &str) -> bool {
        text.chars()
            .any(|ch| ('\u{4e00}'..='\u{9fff}').contains(&ch))
    }

    #[test]
    fn update_errors_match_the_core_in_chinese_and_are_english_otherwise() {
        let json_error = zeeterm_update::parse_manifest("{").unwrap_err();
        let errors = vec![
            json_error,
            UpdateError::BadVersion("v1".into()),
            UpdateError::NoPlatform,
            UpdateError::MissingSignature,
            UpdateError::Base64("bad padding".into()),
            UpdateError::Signature(SignatureProblem::Mismatch),
            UpdateError::Signature(SignatureProblem::WrongKey),
            UpdateError::Signature(SignatureProblem::BadEncoding),
            UpdateError::Signature(SignatureProblem::UnsupportedAlgorithm),
            UpdateError::Signature(SignatureProblem::HttpsRequired {
                url: "http://example.com/a.exe".into(),
            }),
            UpdateError::Signature(SignatureProblem::ControlCharacters),
            UpdateError::Signature(SignatureProblem::NoExpectedFileName),
            UpdateError::Signature(SignatureProblem::Other("some library text".into())),
            UpdateError::MissingSignedVersion,
            UpdateError::SignedVersionMismatch {
                signed: "1.0.0".into(),
                announced: "1.0.1".into(),
            },
            UpdateError::MissingSignedFile,
            UpdateError::SignedFileMismatch {
                signed: "ZeeTerm-Setup-1.0.0.exe".into(),
                expected: "ZeeTerm-Setup-1.0.1.exe".into(),
            },
        ];
        for err in errors {
            assert_eq!(update_error_in(Lang::Zh, &err), err.to_string(), "{err:?}");
            let en = update_error_in(Lang::En, &err);
            // JSON 解析器的原文是英文参数，不会含汉字。
            assert!(!has_cjk(&en), "{err:?} → {en}");
        }
    }

    #[test]
    fn install_errors_match_the_core_in_chinese_and_are_english_otherwise() {
        let errors = [
            InstallError::EmptyVersion,
            InstallError::MissingInstaller,
            InstallError::NotAFile,
            InstallError::NotExe,
            InstallError::NotLinuxPackage,
            InstallError::NotZip,
            InstallError::OutsideCache,
            InstallError::Path(r"C:\cache\x".into()),
            InstallError::Unreadable("access is denied".into()),
            InstallError::HashMismatch,
        ];
        for err in errors {
            assert_eq!(install_error_in(Lang::Zh, &err), err.to_string(), "{err:?}");
            let en = install_error_in(Lang::En, &err);
            assert!(!has_cjk(&en), "{err:?} → {en}");
        }
        let path = install_error_in(Lang::En, &InstallError::Path(r"C:\cache\x".into()));
        assert_eq!(path, r"Cannot resolve the installer path: C:\cache\x");
    }

    #[test]
    fn tar_errors_match_the_core_in_chinese_and_are_english_otherwise() {
        let errors = [
            TarError::NotWritable("read-only file system".into()),
            TarError::ExtractFailed("tar: unexpected EOF".into()),
            TarError::UnsafeEntry("../etc/passwd".into()),
            TarError::MissingFile("zeeterm-mcp".into()),
            TarError::NotRegular("zeeterm".into()),
            TarError::WrongVersion {
                found: "ZeeTerm 1.0.0".into(),
                expected: "ZeeTerm 2.0.0".into(),
            },
            TarError::WrongArchitecture("zeeterm".into()),
            TarError::WrongTopDirectory {
                found: "ZeeTerm-2.0.0-linux-x86_64".into(),
                expected: "ZeeTerm-2.0.0-linux-aarch64".into(),
            },
            TarError::ProbeFailed("no such file".into()),
            TarError::Io(IoStep::Prepare, "disk full".into()),
            TarError::Io(IoStep::Backup, "disk full".into()),
            TarError::Io(IoStep::Replace, "disk full".into()),
            TarError::Io(IoStep::Metadata, "disk full".into()),
        ];
        for err in errors {
            assert_eq!(tar_error_in(Lang::Zh, &err), err.to_string(), "{err:?}");
            let en = tar_error_in(Lang::En, &err);
            assert!(!has_cjk(&en), "{err:?} → {en}");
            assert!(!en.contains('{'), "占位符没替换：{en}");
        }
    }
}
