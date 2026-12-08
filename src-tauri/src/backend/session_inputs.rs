//! Cache for host-loop session inputs (the game catalog and the selected
//! device) plus the explicit invalidation hook the store writers raise.
//!
//! The foreground game-session collector asks for both every second. Reading
//! `game-profiles.json` and `settings.json` each tick is wasted IO, so the
//! collector keeps one cached copy and reloads only after a writer bumps the
//! shared revision. There is no TTL: a cached value survives until the store
//! layer reports a successful write.
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};

static GLOBAL_REVISION: SessionRevision = SessionRevision::new();

/// Monotonic write counter. Writers bump it after the edited file lands.
pub struct SessionRevision(AtomicU64);

impl SessionRevision {
    pub const fn new() -> Self { Self(AtomicU64::new(0)) }
    pub fn invalidate(&self) { self.0.fetch_add(1, Ordering::AcqRel); }
    pub fn current(&self) -> u64 { self.0.load(Ordering::Acquire) }
}

impl Default for SessionRevision {
    fn default() -> Self { Self::new() }
}

/// The revision every native writer bumps and the host session environment
/// reads. Tests can construct a private revision so parallel store tests do
/// not disturb their cache assertions.
pub fn global() -> &'static SessionRevision { &GLOBAL_REVISION }

#[derive(Default)]
pub struct SessionInputsCache {
    revision: u64,
    catalog: Option<Value>,
    device_id: Option<u64>,
}

impl SessionInputsCache {
    pub fn new() -> Self { Self::default() }

    /// The cached catalog for this revision, or one load. A write that lands
    /// while the load runs is not cached, so the next tick reads the newer
    /// document instead of a snapshot taken mid-write.
    pub fn catalog(
        &mut self,
        revision: &SessionRevision,
        load: impl FnOnce() -> Result<Value, String>,
    ) -> Result<Value, String> {
        let before = revision.current();
        if before == self.revision {
            if let Some(catalog) = &self.catalog { return Ok(catalog.clone()); }
        }
        let loaded = load()?;
        if revision.current() == before {
            self.revision = before;
            self.catalog = Some(loaded.clone());
        }
        Ok(loaded)
    }

    /// The cached selected device id (0 when settings carry none), or one
    /// load. The 0 fallback is cached too, so a settings file without a
    /// device id does not trigger a disk read every tick.
    pub fn selected_device(
        &mut self,
        revision: &SessionRevision,
        load: impl FnOnce() -> Option<u64>,
    ) -> u64 {
        let before = revision.current();
        if before == self.revision {
            if let Some(device_id) = self.device_id { return device_id; }
        }
        let loaded = load();
        if revision.current() == before {
            self.revision = before;
            self.device_id = Some(loaded.unwrap_or(0));
        }
        loaded.unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn catalog_is_loaded_once_until_the_revision_changes() {
        let revision = SessionRevision::new();
        let mut cache = SessionInputsCache::new();
        let loads = std::cell::Cell::new(0);
        let load = || {
            loads.set(loads.get() + 1);
            Ok(json!({"catalog": [{"exePath": "c:\\games\\game.exe"}], "settings": []}))
        };
        let first = cache.catalog(&revision, &load).unwrap();
        let second = cache.catalog(&revision, &load).unwrap();
        assert_eq!(first, second);
        assert_eq!(loads.get(), 1);
        revision.invalidate();
        cache.catalog(&revision, &load).unwrap();
        assert_eq!(loads.get(), 2);
    }

    #[test]
    fn selected_device_is_loaded_once_until_the_revision_changes() {
        let revision = SessionRevision::new();
        let mut cache = SessionInputsCache::new();
        let loads = std::cell::Cell::new(0);
        let load = || { loads.set(loads.get() + 1); Some(7) };
        assert_eq!(cache.selected_device(&revision, &load), 7);
        assert_eq!(cache.selected_device(&revision, &load), 7);
        assert_eq!(loads.get(), 1);
        revision.invalidate();
        assert_eq!(cache.selected_device(&revision, &load), 7);
        assert_eq!(loads.get(), 2);
        // A settings file without a device id caches the 0 fallback too.
        revision.invalidate();
        assert_eq!(cache.selected_device(&revision, || { loads.set(loads.get() + 1); None }), 0);
        assert_eq!(cache.selected_device(&revision, &load), 0);
        assert_eq!(loads.get(), 3);
    }

    #[test]
    fn a_write_during_the_load_does_not_cache_the_stale_read() {
        let revision = SessionRevision::new();
        let mut cache = SessionInputsCache::new();
        let loads = std::cell::Cell::new(0);
        cache.catalog(&revision, || {
            loads.set(loads.get() + 1);
            revision.invalidate();
            Ok(json!({"catalog": [], "settings": []}))
        }).unwrap();
        cache.catalog(&revision, || {
            loads.set(loads.get() + 1);
            Ok(json!({"catalog": [{"exePath": "c:\\games\\fresh.exe"}], "settings": []}))
        }).unwrap();
        assert_eq!(loads.get(), 2);
    }

    #[test]
    fn errors_are_returned_and_not_cached() {
        let revision = SessionRevision::new();
        let mut cache = SessionInputsCache::new();
        assert_eq!(cache.catalog(&revision, || Err("disk".into())).unwrap_err(), "disk");
        assert_eq!(cache.catalog(&revision, || Ok(json!({"catalog": []}))).unwrap(), json!({"catalog": []}));
    }
}
