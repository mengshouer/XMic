use std::sync::{Arc, Mutex, MutexGuard};

use xmic_platform_api::{AudioPlatform, EndpointDescriptor};
use xmic_platform_windows::{start_device_change_monitor, DeviceChangeMonitor, WasapiPlatform};

#[cfg(test)]
type TestEndpointResults =
    Mutex<std::collections::VecDeque<Result<Vec<EndpointDescriptor>, String>>>;

/// The active audio endpoints, re-enumerated only when Windows says the device set changed.
///
/// Enumerating is not cheap. It spawns a thread to reach an MTA apartment, creates an
/// `IMMDeviceEnumerator`, asks for six default endpoints, and then opens two property stores for
/// every endpoint it finds. The UI wants the list on every status poll — about once a second while
/// the window is open — and the answer is identical until a device is added, removed, or made the
/// default for a role.
///
/// The invalidation signal is the endpoint notification client the audio engine already uses to
/// rebuild its session on a device change. Here it only has to move a counter.
pub struct EndpointCache {
    monitor: Option<DeviceChangeMonitor>,
    cached: Mutex<Option<Snapshot>>,
    #[cfg(test)]
    test_results: Option<TestEndpointResults>,
}

struct Snapshot {
    generation: u64,
    endpoints: Arc<Vec<EndpointDescriptor>>,
}

impl Default for EndpointCache {
    fn default() -> Self {
        Self::new()
    }
}

impl EndpointCache {
    /// A monitor that refuses to start is not fatal: with no invalidation signal the cache
    /// enumerates every time, which is exactly what it replaced.
    pub fn new() -> Self {
        Self {
            monitor: start_device_change_monitor().ok(),
            cached: Mutex::new(None),
            #[cfg(test)]
            test_results: None,
        }
    }

    #[cfg(test)]
    pub(super) fn with_test_results(
        results: impl IntoIterator<Item = Result<Vec<EndpointDescriptor>, String>>,
    ) -> Self {
        Self {
            monitor: None,
            cached: Mutex::new(None),
            test_results: Some(Mutex::new(results.into_iter().collect())),
        }
    }

    pub fn endpoints(&self) -> Result<Arc<Vec<EndpointDescriptor>>, String> {
        #[cfg(test)]
        if let Some(results) = &self.test_results {
            return lock_unpoisoned(results)
                .pop_front()
                .expect("unexpected endpoint enumeration")
                .map(Arc::new);
        }
        let Some(generation) = self.generation() else {
            return enumerate().map(Arc::new);
        };
        // Held across the enumeration on purpose: a second caller that arrives meanwhile waits, then
        // finds the snapshot this one stored and skips its own enumeration.
        let mut cached = lock_unpoisoned(&self.cached);
        if let Some(snapshot) = cached
            .as_ref()
            .filter(|snapshot| snapshot.generation == generation)
        {
            return Ok(Arc::clone(&snapshot.endpoints));
        }
        // The generation was read *before* enumerating. A device change that lands while the
        // enumeration runs therefore leaves the stored generation behind the monitor's, and the next
        // call enumerates again — one wasted pass is the right price for never serving a list that
        // is already out of date as if it were current.
        let endpoints = Arc::new(enumerate()?);
        *cached = Some(Snapshot {
            generation,
            endpoints: Arc::clone(&endpoints),
        });
        Ok(endpoints)
    }

    /// `None` when there is nothing left to invalidate the cache with, so the caller has to
    /// enumerate.
    fn generation(&self) -> Option<u64> {
        self.monitor
            .as_ref()
            .filter(|monitor| !monitor.worker_finished())
            .map(DeviceChangeMonitor::generation)
    }
}

fn enumerate() -> Result<Vec<EndpointDescriptor>, String> {
    WasapiPlatform::new()
        .active_endpoints()
        .map_err(|error| error.to_string())
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use xmic_platform_api::DataFlow;

    #[test]
    fn test_results_fail_once_then_allow_a_later_success() {
        let endpoint = EndpointDescriptor {
            platform: "windows".into(),
            id: "test-render".into(),
            group_id: None,
            friendly_name: "Synthetic render".into(),
            flow: DataFlow::Render,
            default_roles: vec![],
        };
        let cache = EndpointCache::with_test_results([
            Err("synthetic endpoint failure".to_owned()),
            Ok(vec![endpoint.clone()]),
        ]);

        assert_eq!(cache.endpoints().unwrap_err(), "synthetic endpoint failure");
        assert_eq!(&*cache.endpoints().unwrap(), &[endpoint]);
    }
}
