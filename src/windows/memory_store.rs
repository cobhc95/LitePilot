//! The Local memory file, encrypted with Windows DPAPI for the signed-in Windows user. Read when a message is
//! sent or Settings shows it, never kept in memory.
use crate::core::memory;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
use windows_sys::Win32::Security::Cryptography::*;

fn file(data: &Path) -> PathBuf { data.join("memory.bin") }

unsafe fn crypt(input: &[u8], protect: bool) -> Option<Vec<u8>> {
    let inb = CRYPT_INTEGER_BLOB { cbData: input.len() as u32, pbData: input.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    let ok = if protect {
        CryptProtectData(&inb, std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
    } else {
        CryptUnprotectData(&inb, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
    };
    if ok == 0 || out.pbData.is_null() { return None; }
    let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
    LocalFree(out.pbData as HLOCAL);
    Some(v)
}

pub fn load(data: &Path) -> Vec<String> { load_file(&file(data)) }

/// A list from an encrypted file (the facts list, or the copy kept from the last Google sync). Empty if none.
pub fn load_file(path: &Path) -> Vec<String> {
    let Ok(bytes) = std::fs::read(path) else { return vec![] };
    unsafe { crypt(&bytes, false) }.and_then(|b| String::from_utf8(b).ok()).map(|s| memory::from_json(&s)).unwrap_or_default()
}

/// Writes a list encrypted, through a temporary file so a crash can't leave half a file. Empty removes it.
pub fn save_file(path: &Path, list: &[String]) -> bool {
    if list.is_empty() { return std::fs::remove_file(path).is_ok() || !path.exists(); }
    let Some(enc) = (unsafe { crypt(memory::to_json(list).as_bytes(), true) }) else { return false };
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, enc).is_ok() && std::fs::rename(&tmp, path).is_ok()
}

pub fn save(data: &Path, list: &[String]) -> bool {
    // The plain-text copy for Claude's lookup is rebuilt from the saved list on the next message.
    let _ = std::fs::remove_file(facts_file(data));
    let ok = save_file(&file(data), list);
    if ok { super::gsync::changed(data); }
    ok
}

fn facts_file(data: &Path) -> std::path::PathBuf { data.join("engine-memory").join("claude").join("FACTS.md") }

/// Claude used to keep its own MEMORY.md (and read a plain FACTS.md copy) through file tools. It now saves
/// through [[remember:]] lines like ChatGPT, with no file tools, so its old notes are moved into the encrypted
/// list once and the plain-text files removed.
pub fn adopt_claude_memory(data: &Path, mem: &Path) {
    let _ = std::fs::remove_file(facts_file(data));
    let old = data.join("engine-memory").join("claude").join("MEMORY.md");
    let Ok(text) = std::fs::read_to_string(&old) else { return };
    let mut list = load(mem);
    let before = list.len();
    for l in text.lines() {
        let f = l.trim().trim_start_matches(['-', '*']).trim();
        if !f.is_empty() && !f.starts_with('#') { let _ = memory::add(&mut list, f); }
    }
    if list.len() == before || save(mem, &list) { let _ = std::fs::remove_file(&old); }
}

/// The standing-instructions text for an account in this memory mode. Local and Engine both send the saved
/// facts (Engine adds the AI's own memory on top); Off sends nothing.
pub fn block_for(data: &Path, mode: &str) -> String {
    if mode == "off" { return String::new(); }
    memory::standing(&load(data))
}

/// The facts that relate to this message, when the list is too big to send whole. Empty otherwise.
pub fn relevant_for(data: &Path, mode: &str, message: &str) -> String {
    if mode == "off" { return String::new(); }
    memory::relevant_block(&load(data), message)
}

/// Runs as the memory tool server: reads requests from stdin, answers on stdout, until the assistant hangs up.
pub fn serve_mcp(dir: &Path) {
    use std::io::{BufRead, Write};
    let load = || load(dir);
    let (stdin, mut out) = (std::io::stdin(), std::io::stdout());
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if let Some(reply) = crate::core::mcp::handle(&line, &load) {
            if writeln!(out, "{reply}").is_err() || out.flush().is_err() { break; }
        }
    }
}

#[cfg(test)]
mod tests {
    /// Prints what the real saved list returns for some questions. LITEPILOT_E2E_MEM: the folder with memory.bin;
    /// LITEPILOT_E2E_MSGS: questions separated by '|'.
    #[test]
    #[ignore = "reads the user's real memory list"]
    fn recall_on_real_list() {
        let dir = std::path::PathBuf::from(std::env::var("LITEPILOT_E2E_MEM").unwrap());
        let list = super::load(&dir);
        let chars: usize = list.iter().map(|f| f.len()).sum();
        println!("{} facts, {} chars (~{} tokens)", list.len(), chars, chars / 4);
        let qs = std::env::var("LITEPILOT_E2E_MSGS").unwrap_or_default();
        for q in qs.split('|').filter(|q| !q.is_empty()) {
            let r = crate::core::memory::recall(&list, q, &[]);
            println!("\n== {q:?}: {} related", r.len());
            for (s, i) in r.iter().take(12) { println!("  {s:5.2} #{i} {}", list[*i].chars().take(90).collect::<String>()); }
            println!("  sent with the message: {} chars", crate::core::memory::for_message(&list, q, &[]).len());
        }
        let key = std::env::var("LITEPILOT_E2E_GREP").unwrap_or_default().to_lowercase();
        if !key.is_empty() {
            println!("\n== facts containing {key:?}:");
            for (i, f) in list.iter().enumerate() { if f.to_lowercase().contains(&key) { println!("  #{i} {}", f.chars().take(110).collect::<String>()); } }
        }
    }

    #[test]
    fn encrypts_round_trip() {
        let dir = std::env::temp_dir().join(format!("lp-mem-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let l = vec!["likes tea".to_string(), "PC: Zorblax".into()];
        assert!(super::save(&dir, &l));
        let raw = std::fs::read(dir.join("memory.bin")).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("likes tea"));
        assert_eq!(super::load(&dir), l);
        assert!(super::block_for(&dir, "off").is_empty());
        assert!(super::block_for(&dir, "local").contains("Zorblax"));
        assert!(super::block_for(&dir, "engine").contains("Zorblax"));
        assert!(super::save(&dir, &[]));
        assert!(super::load(&dir).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
