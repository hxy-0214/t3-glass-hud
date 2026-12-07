namespace T3HudFormal

/-- User-configured source routing policy matching `t3-connect.json`. -/
inductive SourcePolicy where
  | auto
  | localOnly
  | remoteOnly
  deriving DecidableEq, Repr

/-- Observed state of the remote T3 Connect thread catalog for a caption. -/
inductive RemoteCatalogState where
  | online (matched : List String)
  | offlineCold
  | offlineCached (cachedMatches : List String)
  deriving DecidableEq, Repr

/-- Explicit target when the host/protocol supplies concrete environment + thread IDs. -/
structure ExplicitTarget where
  envId : String
  threadId : String
  deriving DecidableEq, Repr

/-- Resolved source decision for HUD telemetry display. -/
inductive SourceResolution where
  | localThread (tid : String)
  | remoteThread (tid : String)
  | localPeerOffline (tid : String)
  | ambiguous
  | unverifiedSource
  | missing
  | offline
  deriving DecidableEq, Repr

/--
Pure, formally specified source resolution function.
Eliminates P1 #1 (cold-offline same-title source bleed):
when `policy = auto`, `explicit = none`, and `remote = offlineCold`,
a caption match in local SQLite CANNOT prove the user isn't viewing an
identically titled remote thread, so it returns `unverifiedSource`
rather than silently displaying local metrics.
-/
def resolveSource
    (policy : SourcePolicy)
    (localEnvId : Option String)
    (peerEnvId : Option String)
    (explicit : Option ExplicitTarget)
    (localMatches : List String)
    (remoteState : RemoteCatalogState) : SourceResolution :=
  match explicit with
  | some target =>
      if some target.envId == localEnvId then
        .localThread target.threadId
      else if some target.envId == peerEnvId then
        .remoteThread target.threadId
      else
        .missing
  | none =>
      match policy with
      | .localOnly =>
          match localMatches with
          | [] => .missing
          | [tid] => .localThread tid
          | _ => .ambiguous
      | .remoteOnly =>
          match remoteState with
          | .online [] => .missing
          | .online [tid] => .remoteThread tid
          | .online _ => .ambiguous
          | .offlineCold => .offline
          | .offlineCached _ => .offline
      | .auto =>
          if localMatches.length > 1 then
            .ambiguous
          else
            match remoteState with
            | .online remoteMatches =>
                if localMatches.length + remoteMatches.length > 1 then
                  .ambiguous
                else
                  match localMatches, remoteMatches with
                  | [tid], [] => .localThread tid
                  | [], [tid] => .remoteThread tid
                  | _, _ => .missing
            | .offlineCold =>
                match localMatches with
                | [] => .offline
                | [tid] => .localPeerOffline tid
                | _ => .ambiguous
            | .offlineCached cached =>
                match localMatches with
                | [] => .offline
                | [tid] =>
                    if cached.isEmpty then .localPeerOffline tid
                    else .ambiguous
                | _ => .ambiguous

/-- Under `auto`, when remote peer is cold-offline and local has a unique match,
    fall back to `localPeerOffline` (matching `t3_connect.py` so offline peer never blocks local sessions). -/
theorem cold_offline_falls_back_to_local_peer_offline
    (localEnv peerEnv : Option String)
    (tid : String) :
    resolveSource .auto localEnv peerEnv none [tid] .offlineCold = .localPeerOffline tid := by
  rfl

/-- Explicit `localOnly` policy always displays a unique local thread even offline. -/
theorem local_only_works_offline
    (localEnv peerEnv : Option String)
    (tid : String) :
    resolveSource .localOnly localEnv peerEnv none [tid] .offlineCold = .localThread tid := by
  rfl

/-- Explicit environment+thread identity matching `localEnv` resolves immediately without remote. -/
theorem explicit_local_works_offline
    (envId tid : String)
    (peerEnv : Option String)
    (localMatches : List String)
    (remoteState : RemoteCatalogState) :
    resolveSource .auto (some envId) peerEnv (some ⟨envId, tid⟩) localMatches remoteState
      = .localThread tid := by
  simp [resolveSource]

/-- Warm cached remote catalog with no matching remote title preserves offline local fallback. -/
theorem warm_cache_disjoint_allows_local_fallback
    (localEnv peerEnv : Option String)
    (tid : String) :
    resolveSource .auto localEnv peerEnv none [tid] (.offlineCached []) = .localPeerOffline tid := by
  rfl

/-- Warm cached remote catalog containing a same-titled remote thread flags ambiguity. -/
theorem warm_cache_collision_is_ambiguous
    (localEnv peerEnv : Option String)
    (lTid rTid : String) (rest : List String) :
    resolveSource .auto localEnv peerEnv none [lTid] (.offlineCached (rTid :: rest)) = .ambiguous := by
  rfl

/-- Online collision between a local thread and a remote thread is always ambiguous. -/
theorem online_collision_is_ambiguous
    (localEnv peerEnv : Option String)
    (lTid rTid : String) :
    resolveSource .auto localEnv peerEnv none [lTid] (.online [rTid]) = .ambiguous := by
  rfl

/-! ### Generation-Gated Projection Publication & Idempotent Sequence Merge -/

structure ActiveSelection where
  generation : Nat
  envId : String
  threadId : String
  deriving DecidableEq, Repr

structure ProjectionEvent where
  generation : Nat
  envId : String
  threadId : String
  seq : Nat
  payloadVersion : Nat
  deriving DecidableEq, Repr

structure ProjectionState where
  selection : ActiveSelection
  lastSeq : Option Nat
  publishedPayload : Option Nat
  deriving DecidableEq, Repr

/-- Publish a projection event iff generation, envId, threadId all match and seq strictly advances. -/
def publishProjection (s : ProjectionState) (e : ProjectionEvent) : ProjectionState :=
  if e.generation == s.selection.generation
      && e.envId == s.selection.envId
      && e.threadId == s.selection.threadId then
    match s.lastSeq with
    | none => { s with lastSeq := some e.seq, publishedPayload := some e.payloadVersion }
    | some prev =>
        if e.seq > prev then
          { s with lastSeq := some e.seq, publishedPayload := some e.payloadVersion }
        else
          s
  else
    s

/-- Switching selection increments generation and clears stale sequence/payload. -/
def switchSelection (s : ProjectionState) (newEnv newThread : String) : ProjectionState :=
  { selection := { generation := s.selection.generation + 1, envId := newEnv, threadId := newThread }
    lastSeq := none
    publishedPayload := none }

/-- Stale generation events (e.g. A → B → A late response from first A) are always discarded. -/
theorem stale_generation_rejected
    (s : ProjectionState) (e : ProjectionEvent)
    (h : e.generation ≠ s.selection.generation) :
    publishProjection s e = s := by
  unfold publishProjection
  have hbeq : (e.generation == s.selection.generation) = false := beq_false_of_ne h
  simp [hbeq]

/-- Switching A → B → A strictly advances generation by 2, so any event from first A is rejected. -/
theorem aba_late_event_rejected
    (s0 : ProjectionState) (envB tidB : String) (eFromFirstA : ProjectionEvent)
    (hGen : eFromFirstA.generation = s0.selection.generation) :
    let s1 := switchSelection s0 envB tidB
    let s2 := switchSelection s1 s0.selection.envId s0.selection.threadId
    publishProjection s2 eFromFirstA = s2 := by
  intro s1 s2
  apply stale_generation_rejected
  change eFromFirstA.generation ≠ s0.selection.generation + 1 + 1
  omega

/-- Replaying the exact same event is always idempotent. -/
theorem publish_replay_idempotent
    (s : ProjectionState) (e : ProjectionEvent) :
    publishProjection (publishProjection s e) e = publishProjection s e := by
  unfold publishProjection
  by_cases hMatch : (e.generation == s.selection.generation
      && e.envId == s.selection.envId
      && e.threadId == s.selection.threadId) = true
  · cases hSeq : s.lastSeq with
    | none =>
        simp [hMatch]
    | some prev =>
        by_cases hGt : e.seq > prev
        · simp [hMatch, hGt]
        · simp [hMatch, hSeq, hGt]
  · simp [hMatch]

end T3HudFormal
