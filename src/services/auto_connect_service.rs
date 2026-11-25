use crate::services::state_service::StateService;
use crate::services::wireproxy_service::{WireProxyService, PORT_RANGE_END, PORT_RANGE_START};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Clone)]
pub struct AutoConnectService {
    state_service: StateService,
    wireproxy_service: WireProxyService,
    is_running: Arc<AtomicBool>,
    reserved_ports: Arc<Mutex<HashSet<u16>>>,
}

impl AutoConnectService {
    pub fn new(state_service: StateService, wireproxy_service: WireProxyService) -> Self {
        Self {
            state_service,
            wireproxy_service,
            is_running: Arc::new(AtomicBool::new(false)),
            reserved_ports: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn is_running(&self) -> bool {
        self.is_running.load(Ordering::Relaxed)
    }

    pub fn start(&self, indices: Option<Vec<usize>>, ctx: egui::Context) {
        if self
            .is_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            log::warn!("Auto-connect is already running.");
            return;
        }

        let service = self.clone();
        thread::spawn(move || {
            service.manager_thread(indices, ctx);
        });
    }

    fn manager_thread(&self, indices: Option<Vec<usize>>, ctx: egui::Context) {
        let (limit, all_profiles) = self
            .state_service
            .with_state(|s| (s.port_limit, s.profiles.clone()));

        let candidate_indices: Vec<usize> = match indices {
            Some(list) => list,
            None => (0..all_profiles.len()).collect(),
        };

        let mut queue = VecDeque::new();
        for idx in candidate_indices {
            if let Some(profile) = all_profiles.get(idx) {
                if !self.wireproxy_service.is_process_running(profile.pid) {
                    queue.push_back(profile.name.clone());
                }
            }
        }

        if !queue.is_empty() {
            let max_workers = queue.len().min(4);
            let shared_queue = Arc::new(Mutex::new(queue));
            let mut handles = Vec::with_capacity(max_workers);

            for _ in 0..max_workers {
                let svc = self.clone();
                let q = Arc::clone(&shared_queue);
                let c = ctx.clone();
                handles.push(thread::spawn(move || {
                    svc.worker_thread(q, limit, c);
                }));
            }

            for h in handles {
                let _ = h.join();
            }
        }

        self.reserved_ports.lock().unwrap().clear();
        self.is_running.store(false, Ordering::SeqCst);
        ctx.request_repaint();
        log::info!("Auto-connect process finished.");
    }

    fn worker_thread(&self, queue: Arc<Mutex<VecDeque<String>>>, limit: u32, ctx: egui::Context) {
        loop {
            let profile_name = {
                let mut q = queue.lock().unwrap();
                if q.is_empty() {
                    return;
                }

                if limit > 0 {
                    let used = self.wireproxy_service.get_used_ports();
                    let reserved_count = self.reserved_ports.lock().unwrap().len();
                    if used.len() + reserved_count >= limit as usize {
                        return;
                    }
                }

                match q.pop_front() {
                    Some(name) => name,
                    None => return,
                }
            };

            let profile_opt = self.state_service.with_state(|s| {
                s.profiles.iter().find(|p| p.name == profile_name).cloned()
            });
            let Some(profile) = profile_opt else {
                continue;
            };

            let Some(port) = self.find_and_reserve_port(profile.last_port) else {
                continue;
            };

            let start_res = self.wireproxy_service.start_process(&profile, port);

            self.reserved_ports.lock().unwrap().remove(&port);

            if let Ok(pid) = start_res {
                self.state_service.with_state_mut(|s| {
                    if let Some(p) = s.profiles.iter_mut().find(|p| p.name == profile_name) {
                        p.pid = Some(pid);
                        p.proxy_port = Some(port);
                        p.last_port = Some(port);
                        p.running = true;
                    }
                });
                self.state_service.save_state();
            }

            ctx.request_repaint();
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn find_and_reserve_port(&self, last_port: Option<u16>) -> Option<u16> {
        let used_ports = self.wireproxy_service.get_used_ports();
        let mut reserved = self.reserved_ports.lock().unwrap();

        if let Some(lp) = last_port {
            if !used_ports.contains(&lp)
                && !reserved.contains(&lp)
                && WireProxyService::is_port_free_os(lp)
            {
                reserved.insert(lp);
                return Some(lp);
            }
        }

        for port in PORT_RANGE_START..=PORT_RANGE_END {
            if !used_ports.contains(&port)
                && !reserved.contains(&port)
                && WireProxyService::is_port_free_os(port)
            {
                reserved.insert(port);
                return Some(port);
            }
        }

        None
    }
}
