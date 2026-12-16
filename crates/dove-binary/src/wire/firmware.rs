//! Apple updates and raw firmware: an IPSW's components and what each is
//! (`apple_platform` `components`), an Apple Encrypted Archive member and
//! its key (`aea_inspect`, `aea_dmg_volume`), and a raw image read at the
//! CPU and load address the user gives (`apple_firmware` `select` with
//! `arch` and `base`).
//!
//! Keys are the user's: never saved, never looked up. They pass in one
//! request and nowhere else.

use serde_json::{Value, json};

use super::common::{Status, page_number, parse_address, reply_message, valid_binary_id};
use super::text;

/// Components per page (the engine's default and most).
pub const COMPONENT_PAGE: usize = 64;

/// The arguments for the IPSW's component page at `offset`.
pub fn components_arguments(ipsw: &str, offset: usize) -> Value {
    json!({"binary_id": ipsw, "operation": "components", "offset": offset, "limit": COMPONENT_PAGE})
}

/// What an IPSW member is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentKind {
    BuildManifest,
    RestoreManifest,
    PropertyList,
    Kernelcache,
    /// iBoot, LLB, SEP, the device tree…
    BootChain,
    /// Trust caches, root hashes, mtrees: a disk image's seal.
    VolumeMetadata,
    /// An AEA-encrypted disk image (a restore or system volume).
    EncryptedDiskImage,
    DiskImage,
    DyldCache,
    Other,
}

impl ComponentKind {
    fn parse(kind: &str) -> ComponentKind {
        match kind {
            "build_manifest" => ComponentKind::BuildManifest,
            "restore_manifest" => ComponentKind::RestoreManifest,
            "property_list" => ComponentKind::PropertyList,
            "kernelcache" => ComponentKind::Kernelcache,
            "boot_chain_component" | "firmware" => ComponentKind::BootChain,
            "volume_metadata" => ComponentKind::VolumeMetadata,
            "encrypted_disk_image" => ComponentKind::EncryptedDiskImage,
            "disk_image" => ComponentKind::DiskImage,
            "dyld_shared_cache" | "dyld_cache" => ComponentKind::DyldCache,
            _ => ComponentKind::Other,
        }
    }
}

/// One member of an IPSW, as the update uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    /// The member index `materialize_member` takes.
    pub index: usize,
    pub path: String,
    pub kind: ComponentKind,
    pub encrypted: bool,
    /// The IM4P's four-character type (`krnl`, `ibot`, `sepi`, `dtre`, `trca`).
    pub im4p_type: Option<String>,
    /// The roles the build manifest gives it (`iBoot`, `SEP`, `OS`,
    /// `system_restore_filesystem`…).
    pub roles: Vec<String>,
}

impl Component {
    /// `iBoot`, `SEP`, `DeviceTree`: the name the sidebar shows for a boot
    /// chain member.
    pub fn role_name(&self) -> Option<&str> {
        let preferred = ["iBoot", "LLB", "SEP", "DeviceTree", "iBEC", "iBSS"];
        preferred.iter().find(|role| self.roles.iter().any(|r| r == *role)).copied().or_else(|| self.roles.first().map(String::as_str))
    }

    /// A restore volume (the restore ramdisk), not the system's.
    pub fn is_restore_volume(&self) -> bool {
        self.roles.iter().any(|role| role.contains("restore"))
    }
}

/// One page of an IPSW's components and what the update is.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Components {
    pub components: Vec<Component>,
    pub next_offset: Option<usize>,
    pub total: usize,
    /// `27.3`, `24C69`, `iPhone16,2`.
    pub version: Option<String>,
    pub build: Option<String>,
    pub product_types: Vec<String>,
}

impl Components {
    pub fn parse(reply: &Value) -> Result<Components, String> {
        let rows = reply["components"].as_array().ok_or_else(|| reply_message(reply, "The engine could not list this update's parts."))?;
        let components = rows
            .iter()
            .filter_map(|row| {
                Some(Component {
                    index: page_number(&row["index"])?,
                    path: text::label(row["member_path"].as_str()?),
                    kind: ComponentKind::parse(row["kind"].as_str().unwrap_or_default()),
                    encrypted: row["encrypted"].as_bool().unwrap_or(false),
                    im4p_type: row["im4p_type"].as_str().map(text::label),
                    roles: super::common::string_list(&row["roles"]),
                })
            })
            .collect();
        let product_types = reply["devices"]
            .as_array()
            .map(|devices| devices.iter().flat_map(|device| super::common::string_list(&device["product_types"])).collect())
            .unwrap_or_default();
        Ok(Components {
            components,
            next_offset: page_number(&reply["next_offset"]),
            total: page_number(&reply["total_members"]).unwrap_or(0),
            version: reply["product_version"].as_str().map(text::label),
            build: reply["product_build"].as_str().map(text::label),
            product_types,
        })
    }
}

// ---- Apple Encrypted Archive -------------------------------------------------

/// The arguments to read AEA member `member` of an IPSW, checking `key`
/// when one is given.
pub fn aea_inspect_arguments(ipsw: &str, member: &str, key: Option<&str>) -> Value {
    let mut arguments = json!({"binary_id": ipsw, "operation": "aea_inspect", "member": member});
    if let Some(key) = key {
        arguments["aea_key"] = json!(key);
    }
    arguments
}

/// The arguments to open AEA disk image `member` with `key`: decrypted and
/// decoded straight to its APFS volume, nothing written out.
pub fn aea_volume_arguments(ipsw: &str, member: &str, key: &str) -> Value {
    json!({"binary_id": ipsw, "operation": "aea_dmg_volume", "member": member, "aea_key": key})
}

/// What an AEA archive's header says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aea {
    pub encrypted: bool,
    pub profile: Option<u32>,
    /// A raw 32-byte key opens it.
    pub takes_key: bool,
}

impl Aea {
    pub fn parse(reply: &Value) -> Result<Aea, String> {
        if reply["profile"].is_null() && reply["state"].is_null() {
            return Err(reply_message(reply, "The engine could not read this archive."));
        }
        Ok(Aea {
            encrypted: reply["state"] != "signed_only",
            profile: reply["profile"].as_u64().and_then(|p| u32::try_from(p).ok()),
            takes_key: reply["key_sources"]["symmetric_key"] == "accepted" || reply["key_sources"]["decryption"] == "supported",
        })
    }

    /// `It uses Apple Encrypted Archive, profile 1. Enter its key to open it.
    /// Dove never guesses or looks up keys.`
    pub fn explanation(&self) -> String {
        let profile = self.profile.map(|p| format!(", profile {p}")).unwrap_or_default();
        format!("It uses Apple Encrypted Archive{profile}. Enter its key to open it. Dove never guesses or looks up keys.")
    }
}

/// A key the user typed, as the engine takes it: 64 hex digits or base64
/// of 32 bytes. Spaces are ignored; anything else is refused before it is
/// sent.
pub fn normalize_key(typed: &str) -> Result<String, &'static str> {
    let key: String = typed.chars().filter(|c| !c.is_whitespace()).collect();
    if key.is_empty() {
        return Err("Enter the key.");
    }
    let hex = key.strip_prefix("0x").unwrap_or(&key);
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(hex.to_ascii_lowercase());
    }
    let base64 = key.len() == 44
        && key.ends_with('=')
        && key.trim_end_matches('=').bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/');
    if base64 {
        return Ok(key);
    }
    Err("The key is 64 hexadecimal digits or 44 characters of base64.")
}

/// What a key did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    /// The volume, as a binary of its own.
    Volume {
        binary_id: String,
    },
    /// The key does not open it: the engine's reason.
    WrongKey(String),
    Failed(String),
}

impl Opened {
    pub fn parse(reply: &Value) -> Opened {
        if let Some(id) = reply["binary_id"].as_str().filter(|id| valid_binary_id(id)) {
            return Opened::Volume { binary_id: id.to_owned() };
        }
        let reason = text::label(reply["reason"].as_str().or(reply["message"].as_str()).unwrap_or("The engine could not open it."));
        match reply["failure"].as_str() {
            Some("authentication_failed") => Opened::WrongKey(reason),
            _ => Opened::Failed(reason),
        }
    }
}

// ---- raw firmware --------------------------------------------------------------

/// A CPU a raw image can be read as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cpu {
    Aarch64,
    Arm,
    /// A Cortex-M flash dump: a vector table at the load address.
    CortexM,
}

impl Cpu {
    pub const ALL: [Cpu; 3] = [Cpu::Aarch64, Cpu::Arm, Cpu::CortexM];

    pub fn label(self) -> &'static str {
        match self {
            Cpu::Aarch64 => "AArch64",
            Cpu::Arm => "ARM",
            Cpu::CortexM => "Cortex-M",
        }
    }

    fn arch(self) -> &'static str {
        match self {
            Cpu::Aarch64 => "aarch64",
            Cpu::Arm => "arm",
            Cpu::CortexM => "cortex-m",
        }
    }
}

/// A load address the user typed: hexadecimal, `0x` optional.
pub fn parse_base(typed: &str) -> Result<u64, &'static str> {
    let digits = typed.trim();
    let digits = digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")).unwrap_or(digits).replace(['_', '\''], "");
    if digits.is_empty() {
        return Err("Enter the load address.");
    }
    u64::from_str_radix(&digits, 16).map_err(|_| "The load address is a hexadecimal number, like 0x8000000.")
}

/// The arguments to read raw image `binary_id` as `cpu` loaded at `base`.
pub fn select_arguments(binary_id: &str, cpu: Cpu, base: u64) -> Value {
    json!({"binary_id": binary_id, "operation": "select", "arch": cpu.arch(), "base": super::common::hex(base)})
}

/// The image read at the CPU and address given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selected {
    pub binary_id: String,
    pub entry: Option<u64>,
}

impl Selected {
    pub fn parse(reply: &Value) -> Result<Selected, String> {
        let status = Status::parse(&reply["status"]);
        match reply["binary_id"].as_str().filter(|id| valid_binary_id(id)) {
            Some(id) if status.has_answer() => Ok(Selected {
                binary_id: id.to_owned(),
                entry: parse_address(&reply["cortex_m"]["entry"]).or(parse_address(&reply["entry_address"])),
            }),
            _ => Err(reply_message(reply, "The engine could not read the image at that address.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ipsws_components_say_what_each_member_is() {
        // A hand-written `apple_platform components` reply of a synthetic IPSW.
        let reply = json!({"components": [
            {"index": 0, "kind": "encrypted_disk_image", "member_path": "restore.dmg.aea", "encrypted": true, "roles": ["OS", "system_restore_filesystem"]},
            {"index": 6, "kind": "boot_chain_component", "member_path": "Firmware/iBoot.test.im4p", "im4p_type": "ibot", "roles": ["iBoot"]},
            {"index": 7, "kind": "boot_chain_component", "member_path": "Firmware/sep.test.im4p", "im4p_type": "sepi", "roles": ["RestoreSEP", "SEP", "Yonkers,SepObject"]},
            {"index": 11, "kind": "kernelcache", "member_path": "kernelcache.release.test", "im4p_type": "krnl", "roles": ["KernelCache"]}],
            "devices": [{"product_types": ["iPhone99,1"]}], "next_offset": null, "product_build": "99A1", "product_version": "99.1", "total_members": 12, "status": "complete"});
        let parts = Components::parse(&reply).unwrap();
        assert_eq!((parts.version.as_deref(), parts.build.as_deref(), parts.total), (Some("99.1"), Some("99A1"), 12));
        assert_eq!(parts.product_types, ["iPhone99,1"]);
        assert_eq!(parts.components[0].kind, ComponentKind::EncryptedDiskImage);
        assert!(parts.components[0].encrypted && parts.components[0].is_restore_volume());
        assert_eq!(parts.components[1].role_name(), Some("iBoot"));
        assert_eq!(parts.components[2].role_name(), Some("SEP"));
        assert_eq!(parts.components[3].kind, ComponentKind::Kernelcache);
    }

    #[test]
    fn an_encrypted_archive_asks_for_its_key_in_the_designs_words() {
        let reply = json!({"profile": 1, "profile_name": "hkdf_sha256_aesctr_hmac__symmetric__none", "state": "encrypted", "status": "complete",
            "key_sources": {"decryption": "supported", "symmetric_key": "accepted", "fcs_response": "present_unwrap_with_private_key"}});
        let aea = Aea::parse(&reply).unwrap();
        assert!(aea.encrypted && aea.takes_key);
        assert_eq!(
            aea.explanation(),
            "It uses Apple Encrypted Archive, profile 1. Enter its key to open it. Dove never guesses or looks up keys."
        );
        let wrong = json!({"failure": "authentication_failed", "reason": "AEA authentication failed: root header MAC does not verify: wrong key or altered header", "status": "failed"});
        assert!(matches!(Opened::parse(&wrong), Opened::WrongKey(reason) if reason.contains("wrong key")));
        let opened = json!({"binary_id": "a".repeat(64), "status": "complete"});
        assert_eq!(Opened::parse(&opened), Opened::Volume { binary_id: "a".repeat(64) });
        assert!(matches!(Opened::parse(&json!({"status": "failed", "message": "too big"})), Opened::Failed(_)));
    }

    #[test]
    fn keys_are_checked_before_they_are_sent() {
        let hex = "00112233445566778899AABBCCDDEEFF00112233445566778899aabbccddeeff";
        assert_eq!(normalize_key(&hex[..32]).unwrap_err(), "The key is 64 hexadecimal digits or 44 characters of base64.");
        assert_eq!(normalize_key(hex).unwrap(), hex.to_ascii_lowercase());
        assert_eq!(normalize_key(&format!("0x{hex}")).unwrap(), hex.to_ascii_lowercase());
        assert!(normalize_key("ABEiM0RVZneImaq7zN3u/wARIjNEVWZ3iJmqu8zd7v8=").is_ok());
        assert_eq!(normalize_key("  ").unwrap_err(), "Enter the key.");
    }

    #[test]
    fn raw_firmware_reads_at_the_cpu_and_base_given() {
        assert_eq!(parse_base("0x08000000"), Ok(0x0800_0000));
        assert_eq!(parse_base("8000000"), Ok(0x0800_0000));
        assert_eq!(parse_base("0xffff_fff0"), Ok(0xffff_fff0));
        assert!(parse_base("main").is_err());
        assert!(parse_base("").is_err());
        assert_eq!(
            select_arguments("f", Cpu::CortexM, 0x0800_0000),
            json!({"binary_id": "f", "operation": "select", "arch": "cortex-m", "base": "0x8000000"})
        );
        // `apple_firmware select` of a Cortex-M flash image, cut.
        let reply = json!({"binary_id": "1f251741cae51f83a714ae4ac67d11b6805f05ac3f453c68332e6f8c2cbc4d99", "status": "complete", "kind": "raw_firmware_view",
            "cortex_m": {"base": 134217728, "base_state": "user_supplied", "entry": "0x8000100", "entry_mode": "thumb"}});
        assert_eq!(Selected::parse(&reply).unwrap().entry, Some(0x0800_0100));
        assert!(Selected::parse(&json!({"status": "unsupported", "note": "The payload matches no supported firmware format."})).is_err());
    }
}
