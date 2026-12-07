import T3HudFormal

open T3HudFormal

def esc (s : String) : String :=
  s.replace "\\" "\\\\" |>.replace "\"" "\\\""

def jStr (s : String) : String := "\"" ++ esc s ++ "\""

def jOptStr : Option String → String
  | none => "null"
  | some s => jStr s

def jOptNat : Option Nat → String
  | none => "null"
  | some n => toString n

def policyStr : SourcePolicy → String
  | .auto => "auto"
  | .localOnly => "local"
  | .remoteOnly => "remote"

def resolutionJson : SourceResolution → String
  | .localThread tid => "{\"kind\":\"local\",\"thread_id\":" ++ jStr tid ++ "}"
  | .remoteThread tid => "{\"kind\":\"remote\",\"thread_id\":" ++ jStr tid ++ "}"
  | .localPeerOffline tid => "{\"kind\":\"local_peer_offline\",\"thread_id\":" ++ jStr tid ++ "}"
  | .ambiguous => "{\"kind\":\"ambiguous\",\"thread_id\":null}"
  | .unverifiedSource => "{\"kind\":\"unverified_source\",\"thread_id\":null}"
  | .missing => "{\"kind\":\"missing\",\"thread_id\":null}"
  | .offline => "{\"kind\":\"offline\",\"thread_id\":null}"

def remoteStateJson : RemoteCatalogState → String
  | .online ms => "{\"kind\":\"online\",\"matches\":[" ++ String.intercalate "," (ms.map jStr) ++ "]}"
  | .offlineCold => "{\"kind\":\"offline_cold\",\"matches\":[]}"
  | .offlineCached ms => "{\"kind\":\"offline_cached\",\"matches\":[" ++ String.intercalate "," (ms.map jStr) ++ "]}"

def activityStr : ActivityState → String
  | .idle => "idle"
  | .working => "working"
  | .reasoning => "reasoning"
  | .streaming => "streaming"

def atmosphereStr : AtmosphereState → String
  | .standby => "standby"
  | .idle => "idle"
  | .thinking => "thinking"
  | .streaming => "streaming"
  | .warning => "warning"
  | .critical => "critical"

def phaseStr : HudShapePhase → String
  | .circle => "circle"
  | .capsule => "capsule"
  | .g2Transition => "g2_transition"
  | .g2Panel => "g2_panel"

def sourceCase
    (name : String)
    (policy : SourcePolicy)
    (localEnv peerEnv : Option String)
    (explicit : Option ExplicitTarget)
    (localMatches : List String)
    (remoteState : RemoteCatalogState) : String :=
  let expected := resolveSource policy localEnv peerEnv explicit localMatches remoteState
  let expJson := match explicit with
    | none => "null"
    | some t => "{\"env_id\":" ++ jStr t.envId ++ ",\"thread_id\":" ++ jStr t.threadId ++ "}"
  "{"
    ++ "\"name\":" ++ jStr name ++ ","
    ++ "\"policy\":" ++ jStr (policyStr policy) ++ ","
    ++ "\"local_env\":" ++ jOptStr localEnv ++ ","
    ++ "\"peer_env\":" ++ jOptStr peerEnv ++ ","
    ++ "\"explicit\":" ++ expJson ++ ","
    ++ "\"local_matches\":[" ++ String.intercalate "," (localMatches.map jStr) ++ "],"
    ++ "\"remote_state\":" ++ remoteStateJson remoteState ++ ","
    ++ "\"expected\":" ++ resolutionJson expected
    ++ "}"

def runStreamTrace (events : List (Nat × Nat × Option Nat × String)) : List (Option String) :=
  let k : StreamKey := ⟨"T", "run", "M", "item"⟩
  let rec go (s : LiveWindowState) : List (Nat × Nat × Option Nat × String) → List (Option String)
    | [] => []
    | (stamp, now, started, txt) :: rest =>
        let (s', emit) := observeStream s k txt.toList stamp now started
        (emit.map (fun e => String.ofList e.deltaChars)) :: go s' rest
  go LiveWindowState.empty events

def streamCase (name : String) (events : List (Nat × Nat × Option Nat × String)) : String :=
  let outputs := runStreamTrace events
  let evJson := events.map (fun (st, nw, srt, txt) =>
    "{\"stamp_ms\":" ++ toString st ++ ",\"now_ms\":" ++ toString nw
    ++ ",\"started_ms\":" ++ jOptNat srt ++ ",\"text\":" ++ jStr txt ++ "}")
  "{"
    ++ "\"name\":" ++ jStr name ++ ","
    ++ "\"events\":[" ++ String.intercalate "," evJson ++ "],"
    ++ "\"expected_deltas\":[" ++ String.intercalate "," (outputs.map jOptStr) ++ "]"
    ++ "}"

def atmosphereCase
    (name : String) (active gen : Bool) (act : ActivityState)
    (pct : Option Nat) (warn : Nat) : String :=
  let out := classifyAtmosphere active gen act pct warn
  "{"
    ++ "\"name\":" ++ jStr name ++ ","
    ++ "\"has_active\":" ++ (if active then "true" else "false") ++ ","
    ++ "\"is_generating\":" ++ (if gen then "true" else "false") ++ ","
    ++ "\"activity\":" ++ jStr (activityStr act) ++ ","
    ++ "\"used_pct_x10\":" ++ jOptNat pct ++ ","
    ++ "\"warn_pct_x10\":" ++ toString warn ++ ","
    ++ "\"expected\":" ++ jStr (atmosphereStr out)
    ++ "}"

def morphCase (name : String) (px py : Nat) : String :=
  let f := morphAtPermille px py
  "{"
    ++ "\"name\":" ++ jStr name ++ ","
    ++ "\"px\":" ++ toString px ++ ","
    ++ "\"py\":" ++ toString py ++ ","
    ++ "\"width\":" ++ toString f.width ++ ","
    ++ "\"height\":" ++ toString f.height ++ ","
    ++ "\"radius_x10\":" ++ toString f.radiusX10 ++ ","
    ++ "\"smoothing_x1000\":" ++ toString f.smoothingX1000 ++ ","
    ++ "\"phase\":" ++ jStr (phaseStr f.phase)
    ++ "}"

def main : IO Unit := do
  let srcCases := [
    sourceCase "p1_cold_offline_same_title" .auto (some "local") (some "peer") none ["L"] .offlineCold,
    sourceCase "warm_cache_disjoint_offline" .auto (some "local") (some "peer") none ["L"] (.offlineCached []),
    sourceCase "warm_cache_collision_offline" .auto (some "local") (some "peer") none ["L"] (.offlineCached ["R"]),
    sourceCase "online_collision" .auto (some "local") (some "peer") none ["L"] (.online ["R"]),
    sourceCase "online_local_unique" .auto (some "local") (some "peer") none ["L"] (.online []),
    sourceCase "online_remote_unique" .auto (some "local") (some "peer") none [] (.online ["R"]),
    sourceCase "local_only_offline_cold" .localOnly (some "local") (some "peer") none ["L"] .offlineCold,
    sourceCase "remote_only_offline_cold" .remoteOnly (some "local") (some "peer") none ["L"] .offlineCold,
    sourceCase "explicit_local_offline_cold" .auto (some "local") (some "peer") (some ⟨"local", "L"⟩) ["L"] .offlineCold,
    sourceCase "explicit_remote_target" .auto (some "local") (some "peer") (some ⟨"peer", "R"⟩) [] .offlineCold,
    sourceCase "explicit_unknown_env" .auto (some "local") (some "peer") (some ⟨"other", "X"⟩) [] .offlineCold
  ]
  -- All 6 permutations of the P1 #2 replay sequence + gap + sub-250ms batching
  let eA := (1500, 3000, some 1000, "a")
  let eB := (2000, 3000, some 1000, "ab")
  let eC := (2500, 3000, some 1000, "abc")
  let stCases := [
    streamCase "p1_perm_bac" [eB, eA, eC],
    streamCase "p1_perm_abc" [eA, eB, eC],
    streamCase "p1_perm_acb" [eA, eC, eB],
    streamCase "p1_perm_bca" [eB, eC, eA],
    streamCase "p1_perm_cab" [eC, eA, eB],
    streamCase "p1_perm_cba" [eC, eB, eA],
    streamCase "sub_250ms_accumulates" [(1000, 1100, some 500, "hi"), (1100, 1200, some 500, "hi!"), (1300, 1350, some 500, "hi!!")],
    streamCase "stale_gap_resets" [(1000, 10000, some 500, "old")]
  ]
  let atmCases := [
    atmosphereCase "standby_no_active" false false .idle none 800,
    atmosphereCase "idle_active" true false .idle (some 350) 800,
    atmosphereCase "thinking_reasoning" true true .reasoning (some 500) 800,
    atmosphereCase "streaming_active" true true .streaming (some 600) 800,
    atmosphereCase "warning_overrides_streaming" true true .streaming (some 800) 800,
    atmosphereCase "critical_overrides_streaming" true true .streaming (some 920) 800,
    atmosphereCase "critical_high_pct" true false .idle (some 985) 800
  ]
  let mphCases := [
    morphCase "circle_0ms" 0 0,
    morphCase "capsule_70ms" 450 220,
    morphCase "capsule_boundary" 600 300,
    morphCase "g2_mid_132ms" 820 520,
    morphCase "panel_330ms" 1000 1000,
    morphCase "clamped_overflow" 1500 1200
  ]
  let doc := "{"
    ++ "\"schema_version\":1,"
    ++ "\"lean_version\":\"4.36.0\","
    ++ "\"source_cases\":[" ++ String.intercalate "," srcCases ++ "],"
    ++ "\"stream_cases\":[" ++ String.intercalate "," stCases ++ "],"
    ++ "\"atmosphere_cases\":[" ++ String.intercalate "," atmCases ++ "],"
    ++ "\"morph_cases\":[" ++ String.intercalate "," mphCases ++ "]"
    ++ "}\n"
  IO.println doc
