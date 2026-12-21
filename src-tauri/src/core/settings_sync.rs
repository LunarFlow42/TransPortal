//! Settings writer terms live in the application process, shared by all
//! webview processes. UUIDs identify sessions; they do not order them.
use std::collections::HashMap;
use std::sync::Mutex;

const MAX_SAFE_EPOCH: u64 = (1_u64 << 53) - 1;

#[derive(Default)]
struct Epochs {
    next: u64,
    sessions: HashMap<String, u64>,
}

impl Epochs {
    fn claim(&mut self, session: &str) -> Result<u64, String> {
        if session.is_empty() || session.len() > 128 {
            return Err("设置 writer 会话编号无效。".into());
        }
        if let Some(epoch) = self.sessions.get(session) {
            return Ok(*epoch);
        }
        let epoch = self
            .next
            .checked_add(1)
            .filter(|next| *next <= MAX_SAFE_EPOCH)
            .ok_or("设置 writer 代次已耗尽，请重新启动应用。")?;
        self.next = epoch;
        self.sessions.insert(session.to_owned(), epoch);
        Ok(epoch)
    }
}

#[derive(Default)]
pub struct SettingsWriterEpochs(Mutex<Epochs>);

impl SettingsWriterEpochs {
    pub fn claim(&self, session: &str) -> Result<u64, String> {
        self.0
            .lock()
            .map_err(|_| "设置 writer 代次服务不可用。".to_string())?
            .claim(session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn restarted_webviews_get_ordered_terms_and_old_retries_keep_their_term() {
        let service = SettingsWriterEpochs::default();
        assert_eq!(service.claim("z-old-writer").unwrap(), 1);
        assert_eq!(service.claim("a-new-writer").unwrap(), 2);
        assert_eq!(service.claim("z-old-writer").unwrap(), 1);
        assert_eq!(service.claim("third-writer").unwrap(), 3);
    }

    #[test]
    fn simultaneous_claims_serialize_and_duplicate_claims_are_idempotent() {
        let service = Arc::new(SettingsWriterEpochs::default());
        let barrier = Arc::new(Barrier::new(5));
        let tasks: Vec<_> = (0..4)
            .map(|i| {
                let service = service.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    service.claim(&format!("writer-{i}")).unwrap()
                })
            })
            .collect();
        barrier.wait();
        let mut terms: Vec<_> = tasks.into_iter().map(|t| t.join().unwrap()).collect();
        terms.sort();
        assert_eq!(terms, [1, 2, 3, 4]);
        for i in 0..4 {
            assert!((1..=4).contains(&service.claim(&format!("writer-{i}")).unwrap()));
        }
        assert_eq!(service.claim("next").unwrap(), 5);
    }

    #[test]
    fn exhausted_or_invalid_terms_do_not_wrap_or_mutate_the_registry() {
        let mut epochs = Epochs {
            next: MAX_SAFE_EPOCH,
            ..Default::default()
        };
        epochs.sessions.insert("existing".into(), 1);
        assert!(epochs.claim("new").is_err());
        assert_eq!(epochs.claim("existing").unwrap(), 1);
        assert!(epochs.claim("").is_err());
        assert_eq!(epochs.next, MAX_SAFE_EPOCH);
        assert_eq!(epochs.sessions.len(), 1);
    }
}
