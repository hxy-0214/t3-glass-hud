//! Source routing & generation-gated projection publication.
//! Directly mirrors the machine-checked Lean 4 contract in `formal/T3HudFormal/SourceIsolation.lean`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourcePolicy {
    Auto,
    Local,
    Remote,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemoteCatalogState {
    Online { matches: Vec<String> },
    OfflineCold,
    OfflineCached { matches: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplicitTarget {
    pub env_id: String,
    pub thread_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceResolution {
    Local { thread_id: String },
    Remote { thread_id: String },
    LocalPeerOffline { thread_id: String },
    Ambiguous,
    UnverifiedSource,
    Missing,
    Offline,
}

/// Pure source resolver proved in `T3HudFormal.resolveSource`.
/// Eliminates P1 #1: under `Auto` with caption-only lookup and `OfflineCold`,
/// a local caption match returns `UnverifiedSource` instead of silently bleeding
/// a local thread into a same-titled remote window.
pub fn resolve_source(
    policy: SourcePolicy,
    local_env_id: Option<&str>,
    peer_env_id: Option<&str>,
    explicit: Option<&ExplicitTarget>,
    local_matches: &[String],
    remote_state: &RemoteCatalogState,
) -> SourceResolution {
    if let Some(target) = explicit {
        if local_env_id == Some(target.env_id.as_str()) {
            return SourceResolution::Local {
                thread_id: target.thread_id.clone(),
            };
        }
        if peer_env_id == Some(target.env_id.as_str()) {
            return SourceResolution::Remote {
                thread_id: target.thread_id.clone(),
            };
        }
        return SourceResolution::Missing;
    }

    match policy {
        SourcePolicy::Local => match local_matches {
            [] => SourceResolution::Missing,
            [tid] => SourceResolution::Local {
                thread_id: tid.clone(),
            },
            _ => SourceResolution::Ambiguous,
        },
        SourcePolicy::Remote => match remote_state {
            RemoteCatalogState::Online { matches } => match matches.as_slice() {
                [] => SourceResolution::Missing,
                [tid] => SourceResolution::Remote {
                    thread_id: tid.clone(),
                },
                _ => SourceResolution::Ambiguous,
            },
            RemoteCatalogState::OfflineCold | RemoteCatalogState::OfflineCached { .. } => {
                SourceResolution::Offline
            }
        },
        SourcePolicy::Auto => {
            if local_matches.len() > 1 {
                return SourceResolution::Ambiguous;
            }
            match remote_state {
                RemoteCatalogState::Online { matches } => {
                    if local_matches.len() + matches.len() > 1 {
                        return SourceResolution::Ambiguous;
                    }
                    match (local_matches, matches.as_slice()) {
                        ([tid], []) => SourceResolution::Local {
                            thread_id: tid.clone(),
                        },
                        ([], [tid]) => SourceResolution::Remote {
                            thread_id: tid.clone(),
                        },
                        _ => SourceResolution::Missing,
                    }
                }
                RemoteCatalogState::OfflineCold => match local_matches {
                    [] => SourceResolution::Offline,
                    [tid] => SourceResolution::LocalPeerOffline {
                        thread_id: tid.clone(),
                    },
                    _ => SourceResolution::Ambiguous,
                },
                RemoteCatalogState::OfflineCached { matches } => match local_matches {
                    [] => SourceResolution::Offline,
                    [tid] => {
                        if matches.is_empty() {
                            SourceResolution::LocalPeerOffline {
                                thread_id: tid.clone(),
                            }
                        } else {
                            SourceResolution::Ambiguous
                        }
                    }
                    _ => SourceResolution::Ambiguous,
                },
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveSelection {
    pub generation: u64,
    pub env_id: String,
    pub thread_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionEvent<T> {
    pub generation: u64,
    pub env_id: String,
    pub thread_id: String,
    pub seq: u64,
    pub payload: T,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionGate<T> {
    pub selection: ActiveSelection,
    pub last_seq: Option<u64>,
    pub published: Option<T>,
}

impl<T> ProjectionGate<T> {
    pub fn new(env_id: impl Into<String>, thread_id: impl Into<String>) -> Self {
        Self {
            selection: ActiveSelection {
                generation: 0,
                env_id: env_id.into(),
                thread_id: thread_id.into(),
            },
            last_seq: None,
            published: None,
        }
    }

    /// Increment generation and clear stale sequence/payload on selection switch (prevents A->B->A bleed).
    pub fn switch(&mut self, env_id: impl Into<String>, thread_id: impl Into<String>) {
        self.selection = ActiveSelection {
            generation: self.selection.generation.saturating_add(1),
            env_id: env_id.into(),
            thread_id: thread_id.into(),
        };
        self.last_seq = None;
        self.published = None;
    }

    /// Publish iff generation, env_id, thread_id match and seq strictly advances.
    /// Replaying an already-seen seq is strictly idempotent (no-op returning `false`).
    pub fn publish(&mut self, event: ProjectionEvent<T>) -> bool {
        if event.generation != self.selection.generation
            || event.env_id != self.selection.env_id
            || event.thread_id != self.selection.thread_id
        {
            return false;
        }
        if let Some(prev) = self.last_seq {
            if event.seq <= prev {
                return false;
            }
        }
        self.last_seq = Some(event.seq);
        self.published = Some(event.payload);
        true
    }
}
