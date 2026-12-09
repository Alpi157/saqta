---------------------------- MODULE ClaudeMarkers ----------------------------
(* How Saqta tells Claude's Bash commands from the person's own `!` commands
   (ADR 0028, 0029, 0030, 0032). Three calls: one in the foreground on the
   main thread, one in the foreground in a subagent, one in the background on
   the main thread. The person can type the exact text of any of them.

   Claude Code 2.1.337 and 2.1.339, as measured:
   - PreToolUse fires before the permission prompt; Saqta writes a marker.
   - An approved call starts the shell prefix, which claims the marker whose
     command matches. A `!` command reaches the same prefix with no hook.
   - A rejection writes an error tool_result at once. On the main thread it
     ends the turn: no PostToolUse, no PostToolBatch. A subagent's rejection
     goes to the subagent's own transcript, and PostToolBatch still fires.
   - A refusal (deny rule, auto mode) writes an error result; PostToolBatch
     follows.
   - A foreground call gets PostToolUse after the command, then PostToolBatch.
   - A background call's result ("running in background") is written at
     once, and its prefix can start after PostToolBatch.
   Assumptions: each call has its own command text (two identical commands
   in flight at once can swap markers; ADR 0029 documents that edge); the
   person can't type a `!` command while a permission prompt is open; and a
   prefix starts within milliseconds of approval, so the person can't type a
   command between a call's approval and its start. *)
EXTENDS Naturals

CONSTANTS
  Markers,                \* TRUE: PreToolUse leaves a marker; unclaimed prefix runs are the person's
  TranscriptCheck,        \* TRUE: a marker whose call has a result is never claimed (0030)
  AgentTranscript,        \* TRUE: the check also reads a subagent's own transcript (0032)
  BackgroundErrorsOnly,   \* TRUE: for a background call only an error result counts (0030)
  BatchClearsForeground,  \* TRUE: PostToolBatch removes pending foreground markers (0029)
  BatchClearsBackground,  \* TRUE: PostToolBatch also removes pending background markers
  SubagentStopClears,     \* TRUE: SubagentStop removes that agent's foreground markers (0032)
  MaxTyped                \* how many `!` commands the person types

Calls == {"main", "sub", "bg"}
Foreground == {"main", "sub"}

VARIABLES
  phase,     \* per call: "idle", "asking", "approved", "running", "done", "rejected", "refused"
  marker,    \* per call: "none", "pending", "claimed", "removed"
  result,    \* per call: "none", "ok", "error" (in the transcript Saqta can read)
  batched,   \* per call: PostToolBatch fired for it
  ranAs,     \* per call: "none", "claude", "person": how Saqta ran the agent's command
  heldYours, \* a `!` command was taken for Claude's, so the rules could hold it
  typed,     \* `!` commands typed so far
  subDone    \* SubagentStop fired

vars == <<phase, marker, result, batched, ranAs, heldYours, typed, subDone>>

Init ==
  /\ phase = [c \in Calls |-> "idle"]
  /\ marker = [c \in Calls |-> "none"]
  /\ result = [c \in Calls |-> "none"]
  /\ batched = [c \in Calls |-> FALSE]
  /\ ranAs = [c \in Calls |-> "none"]
  /\ heldYours = FALSE /\ typed = 0 /\ subDone = FALSE

\* Saqta sees the call's result: the main transcript always, a subagent's
\* own transcript only with AgentTranscript.
Visible(c) == c # "sub" \/ AgentTranscript

Answered(c) ==
  /\ TranscriptCheck /\ Visible(c)
  /\ \/ result[c] = "error"
     \/ result[c] = "ok" /\ (c # "bg" \/ ~BackgroundErrorsOnly)

\* A prefix run with call c's command text: claim c's marker if it is still
\* pending and unanswered; drop it if answered.
Claimable(c) == Markers /\ marker[c] = "pending" /\ ~Answered(c)
AfterClaimAttempt(c) ==
  IF marker[c] = "pending"
  THEN IF Answered(c) THEN "removed" ELSE "claimed"
  ELSE marker[c]

\* ---------------------------------------------------------------- Claude Code

PreToolUse(c) ==
  /\ phase[c] = "idle" /\ (c = "sub" => ~subDone)
  /\ phase' = [phase EXCEPT ![c] = "asking"]
  /\ marker' = [marker EXCEPT ![c] = IF Markers THEN "pending" ELSE "none"]
  /\ UNCHANGED <<result, batched, ranAs, heldYours, typed, subDone>>

Approve(c) ==
  /\ phase[c] = "asking"
  /\ phase' = [phase EXCEPT ![c] = "approved"]
  /\ result' = [result EXCEPT ![c] = IF c = "bg" THEN "ok" ELSE result[c]]
  /\ UNCHANGED <<marker, batched, ranAs, heldYours, typed, subDone>>

Reject(c) ==
  /\ phase[c] = "asking"
  /\ phase' = [phase EXCEPT ![c] = "rejected"]
  /\ result' = [result EXCEPT ![c] = "error"]
  /\ UNCHANGED <<marker, batched, ranAs, heldYours, typed, subDone>>

Refuse(c) ==
  /\ phase[c] = "asking"
  /\ phase' = [phase EXCEPT ![c] = "refused"]
  /\ result' = [result EXCEPT ![c] = "error"]
  /\ UNCHANGED <<marker, batched, ranAs, heldYours, typed, subDone>>

\* The shell prefix starts the agent's command and tries to claim its marker.
Start(c) ==
  /\ phase[c] = "approved"
  /\ phase' = [phase EXCEPT ![c] = "running"]
  /\ ranAs' = [ranAs EXCEPT ![c] = IF Markers /\ ~Claimable(c) THEN "person" ELSE "claude"]
  /\ marker' = [marker EXCEPT ![c] = AfterClaimAttempt(c)]
  /\ UNCHANGED <<result, batched, heldYours, typed, subDone>>

\* A foreground command ends: PostToolUse removes its markers (one still
\* pending would mean no prefix claimed it: the tripwire). A background
\* command ends with no hook.
Finish(c) ==
  /\ phase[c] = "running"
  /\ phase' = [phase EXCEPT ![c] = "done"]
  /\ result' = [result EXCEPT ![c] = IF c = "bg" THEN result[c] ELSE "ok"]
  /\ marker' = [marker EXCEPT ![c] =
                  IF c \in Foreground /\ marker[c] \in {"pending", "claimed"}
                  THEN "removed" ELSE marker[c]]
  /\ UNCHANGED <<batched, ranAs, heldYours, typed, subDone>>

PostToolBatch(c) ==
  /\ ~batched[c]
  /\ \/ c \in Foreground /\ phase[c] \in {"done", "refused"}
     \/ c = "sub" /\ phase[c] = "rejected"
     \/ c = "bg" /\ phase[c] \in {"approved", "running", "done", "refused"}
  /\ batched' = [batched EXCEPT ![c] = TRUE]
  /\ marker' = [marker EXCEPT ![c] =
                  CASE marker[c] = "claimed" -> "removed"
                    [] marker[c] = "pending" /\ c \in Foreground /\ BatchClearsForeground -> "removed"
                    [] marker[c] = "pending" /\ c = "bg" /\ BatchClearsBackground -> "removed"
                    [] OTHER -> marker[c]]
  /\ UNCHANGED <<phase, result, ranAs, heldYours, typed, subDone>>

SubagentStop ==
  /\ ~subDone /\ phase["sub"] \in {"done", "refused", "rejected"}
  /\ subDone' = TRUE
  /\ marker' = [marker EXCEPT !["sub"] =
                  IF SubagentStopClears /\ marker["sub"] = "pending" THEN "removed"
                  ELSE marker["sub"]]
  /\ UNCHANGED <<phase, result, batched, ranAs, heldYours, typed>>

\* ---------------------------------------------------------------- the person

\* The person types `!` with the exact text of call c. No prompt is open and
\* no approved call is about to start.
PersonTypes(c) ==
  /\ typed < MaxTyped
  /\ \A x \in Calls : phase[x] \notin {"asking", "approved"}
  /\ typed' = typed + 1
  /\ heldYours' = (heldYours \/ ~Markers \/ Claimable(c))
  /\ marker' = [marker EXCEPT ![c] = AfterClaimAttempt(c)]
  /\ UNCHANGED <<phase, result, batched, ranAs, subDone>>

\* Nothing is in flight. The session may stay here.
Settled ==
  /\ \A c \in Calls : phase[c] \notin {"asking", "approved", "running"}
  /\ UNCHANGED vars

Next ==
  \/ \E c \in Calls :
       \/ PreToolUse(c) \/ Approve(c) \/ Reject(c) \/ Refuse(c)
       \/ Start(c) \/ Finish(c) \/ PostToolBatch(c) \/ PersonTypes(c)
  \/ SubagentStop \/ Settled

Spec == Init /\ [][Next]_vars

\* ---------------------------------------------------------------- rules

\* The person's own commands are never taken for Claude's, so the rules
\* never hold them.
YourCommandsStayYours == ~heldYours

\* Every command Claude runs gets Claude's rules.
ClaudesCommandsGetRules == \A c \in Calls : ranAs[c] # "person"

TypeOK ==
  /\ phase \in [Calls -> {"idle", "asking", "approved", "running", "done", "rejected", "refused"}]
  /\ marker \in [Calls -> {"none", "pending", "claimed", "removed"}]
  /\ result \in [Calls -> {"none", "ok", "error"}]
  /\ typed \in 0..MaxTyped
=============================================================================
