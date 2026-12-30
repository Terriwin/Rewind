//! One locale for the UI, tray and worker messages. Capture keys stay stable.
use std::sync::atomic::{AtomicBool, Ordering};
static ENGLISH: AtomicBool = AtomicBool::new(false);
pub fn set(english: bool) {
    ENGLISH.store(english, Ordering::Relaxed)
}
pub fn english() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}
pub fn tr<'a>(ru: &'a str, en: &'a str) -> &'a str {
    if english() { en } else { ru }
}
macro_rules! tr_format{
 ($ru:literal,$en:literal $(,$arg:expr)* $(,)?)=>{
 if crate::language::english(){format!($en $(,$arg)*)}else{format!($ru $(,$arg)*)}
 }
}
