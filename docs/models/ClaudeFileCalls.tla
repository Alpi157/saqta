--------------------------- MODULE ClaudeFileCalls ---------------------------
(* How Saqta records Claude Code's file tools (Edit, Write, MultiEdit,
   NotebookEdit), ADR 0032. One file, one call on the main thread and one in a
   background subagent, and a person who can change the file at any time.

   Claude Code 2.1.339, as measured on December 8, 2026:
   - PreToolUse fires before the permission prompt.
   - A rejection on the main thread writes the call's tool_result to the
     transcript and ends the turn: no PostToolUse, no PostToolBatch. Whether
     Stop fires then is unmeasured, so the model allows both.
   - A rejected subagent call also gets its result at once, and PostToolBatch
     still fires, because the subagent goes on.
   - A refusal by a permission rule (a symlink target, a deny rule) or by auto
     mode writes the result, then PostToolBatch fires.
   - An approved call writes the file, then PostToolUse, then PostToolBatch.
   - Stop fires when the main thread's turn ends while a background subagent
     can still be working. SubagentStop fires when that subagent ends.
   - SessionEnd fires when Claude Code exits. A crash sends nothing.
   - A batch entry has no field for an error. Its text says whether the call
     worked, and so does the result in the transcript.
   A hook run can fail. The model lets any PostToolUse and any PostToolBatch be
   lost; a lost closing event of another kind only keeps a call open longer.

   Saqta, as built in M7b: PreToolUse opens a record and keeps a copy of the
   file. A closing event closes the record. When nothing reported the call in
   time, what is there then can be the person's change, so a plain undo
   refuses. The constants are design choices,
   so one spec checks the built design and the tempting shortcuts against the
   same rules. *)
EXTENDS Naturals

CONSTANTS
  Observe,       \* TRUE: closing compares the file with the copy (built).
                 \* FALSE: closing trusts the event: PostToolUse means
                 \*        changed, any other event means unchanged.
  PromptCloses,  \* "answered": UserPromptSubmit closes calls that have a
                 \*             transcript result (built). "all": every call.
  StopCloses,    \* "own": Stop closes the main thread's calls (built).
                 \* "all": every open call.
  GoneSweep,     \* TRUE: SessionStart, gc and undo close the calls of a
                 \*       Claude Code process that is gone (built).
  Reports,       \* what says that the call finished, so that a plain undo may
                 \* take what is there for Claude's work. "worked":
                 \* PostToolUse, or a batch that says the call worked (built).
                 \* "batch": any batch that lists the call. "transcript": a
                 \* good result in the transcript too, whenever Saqta reads
                 \* it. "any": every closing event.
  MaxEdits       \* how many times the person changes the file

Calls == {"main", "sub"}

VARIABLES
  phase,    \* per call: "idle", "asking", "approved", "written", "reported",
            \*           "rejected", "refused", "aborted"
  result,   \* per call: Claude Code wrote the call's tool_result
  batched,  \* per call: PostToolBatch fired for it, or was lost
  record,   \* per call: "none", "open", "journaled", "dropped"
  copy,     \* per call: the file version kept at PreToolUse
  wrote,    \* per call: the tool replaced the file
  trusted,  \* per call: a plain undo takes what was there at closing for
            \*           Claude's work
  late,     \* per call: the person changed the file while the record was open
            \*           and no event could report the call any more
  file,     \* the file's version; every write makes a new one
  edits,    \* the person's changes so far
  turn,     \* "busy" or "ended": the main thread's turn
  claude,   \* "alive" or "gone"
  session   \* "open", "ended" (SessionEnd ran) or "next" (a later session started)

vars == <<phase, result, batched, record, copy, wrote, trusted, late, file, edits, turn, claude, session>>

Init ==
  /\ phase = [c \in Calls |-> "idle"]
  /\ result = [c \in Calls |-> FALSE]
  /\ batched = [c \in Calls |-> FALSE]
  /\ record = [c \in Calls |-> "none"]
  /\ copy = [c \in Calls |-> 0]
  /\ wrote = [c \in Calls |-> FALSE]
  /\ trusted = [c \in Calls |-> FALSE]
  /\ late = [c \in Calls |-> FALSE]
  /\ file = 0 /\ edits = 0 /\ turn = "busy" /\ claude = "alive" /\ session = "open"

Live == claude = "alive" /\ session = "open"

\* The call can still change the file.
Writable(c) == claude = "alive" /\ phase[c] \in {"asking", "approved"}

\* What a closing records for call c, given how it was closed.
Journals(c, how) ==
  IF Observe THEN file # copy[c] ELSE how = "post"

\* The result of a call that worked: Claude Code wrote the file.
Worked(c) == result[c] /\ wrote[c]

\* Whether a closing counts as a report. "how" is "post", "batch" or "event".
Reported(c, how) ==
  \/ how = "post"
  \/ how = "batch" /\ (Worked(c) \/ Reports = "batch")
  \/ Reports = "transcript" /\ Worked(c)
  \/ Reports = "any"

\* Close every open call in S.
CloseAll(S, how) ==
  /\ record' = [c \in Calls |->
                  IF c \in S /\ record[c] = "open"
                  THEN IF Journals(c, how) THEN "journaled" ELSE "dropped"
                  ELSE record[c]]
  /\ trusted' = [c \in Calls |->
                   IF c \in S /\ record[c] = "open"
                   THEN Journals(c, how) /\ Reported(c, how)
                   ELSE trusted[c]]

\* PostToolUse or PostToolBatch can still come for the call.
CanReport(c) ==
  /\ Live
  /\ \/ phase[c] \in {"asking", "approved", "written"}
     \/ phase[c] = "rejected" /\ c = "sub" /\ ~batched[c]
     \/ phase[c] \in {"reported", "refused"} /\ ~batched[c]

Untouched == UNCHANGED <<result, batched, copy, wrote, late, file, edits, turn, claude, session>>

\* ---------------------------------------------------------------- Claude Code

PreToolUse(c) ==
  /\ Live /\ phase[c] = "idle"
  /\ c = "main" => turn = "busy"
  /\ phase' = [phase EXCEPT ![c] = "asking"]
  /\ record' = [record EXCEPT ![c] = "open"]
  /\ copy' = [copy EXCEPT ![c] = file]
  /\ UNCHANGED <<result, batched, wrote, trusted, late, file, edits, turn, claude, session>>

Approve(c) ==
  /\ Live /\ phase[c] = "asking"
  /\ phase' = [phase EXCEPT ![c] = "approved"]
  /\ UNCHANGED <<record, trusted>> /\ Untouched

\* A rejection ends the main thread's turn with no further event.
Reject(c) ==
  /\ Live /\ phase[c] = "asking"
  /\ phase' = [phase EXCEPT ![c] = "rejected"]
  /\ result' = [result EXCEPT ![c] = TRUE]
  /\ turn' = IF c = "main" THEN "ended" ELSE turn
  /\ UNCHANGED <<batched, record, copy, wrote, trusted, late, file, edits, claude, session>>

\* A permission rule or auto mode refuses, or the call fails before writing.
Refuse(c) ==
  /\ Live /\ phase[c] \in {"asking", "approved"}
  /\ phase' = [phase EXCEPT ![c] = "refused"]
  /\ result' = [result EXCEPT ![c] = TRUE]
  /\ UNCHANGED <<batched, record, copy, wrote, trusted, late, file, edits, turn, claude, session>>

Write(c) ==
  /\ Live /\ phase[c] = "approved"
  /\ phase' = [phase EXCEPT ![c] = "written"]
  /\ wrote' = [wrote EXCEPT ![c] = TRUE]
  /\ file' = file + 1
  /\ UNCHANGED <<result, batched, record, copy, trusted, late, edits, turn, claude, session>>

PostToolUse(c) ==
  /\ Live /\ phase[c] = "written"
  /\ phase' = [phase EXCEPT ![c] = "reported"]
  /\ result' = [result EXCEPT ![c] = TRUE]
  /\ CloseAll({c}, "post")
  /\ UNCHANGED <<batched, copy, wrote, late, file, edits, turn, claude, session>>

\* The PostToolUse hook run failed: Claude Code goes on without it.
PostToolUseLost(c) ==
  /\ Live /\ phase[c] = "written"
  /\ phase' = [phase EXCEPT ![c] = "reported"]
  /\ result' = [result EXCEPT ![c] = TRUE]
  /\ UNCHANGED <<batched, record, copy, wrote, trusted, late, file, edits, turn, claude, session>>

BatchDue(c) ==
  /\ Live /\ ~batched[c]
  /\ \/ phase[c] \in {"reported", "refused"}
     \/ phase[c] = "rejected" /\ c = "sub"

PostToolBatch(c) ==
  /\ BatchDue(c)
  /\ batched' = [batched EXCEPT ![c] = TRUE]
  /\ CloseAll({c}, "batch")
  /\ UNCHANGED <<phase, result, copy, wrote, late, file, edits, turn, claude, session>>

\* The PostToolBatch hook run failed too.
PostToolBatchLost(c) ==
  /\ BatchDue(c)
  /\ batched' = [batched EXCEPT ![c] = TRUE]
  /\ UNCHANGED <<phase, result, record, copy, wrote, trusted, late, file, edits, turn, claude, session>>

\* The main thread's turn ends. It can't while its own call is asking, about
\* to write or written without a report. After a rejection the turn is over
\* already, and Stop may come or not: the model allows both.
Stop ==
  /\ Live
  /\ phase["main"] \notin {"asking", "approved", "written"}
  /\ turn' = "ended"
  /\ CloseAll(IF StopCloses = "own" THEN {"main"} ELSE Calls, "event")
  /\ UNCHANGED <<phase, result, batched, copy, wrote, late, file, edits, claude, session>>

SubagentStop ==
  /\ Live
  /\ phase["sub"] \in {"reported", "refused", "rejected"}
  /\ record["sub"] = "open"
  /\ CloseAll({"sub"}, "event")
  /\ Untouched /\ UNCHANGED phase

\* The person sends a prompt (or Claude Code injects a task notification).
UserPromptSubmit ==
  /\ Live /\ turn = "ended"
  /\ turn' = "busy"
  /\ CloseAll(IF PromptCloses = "answered"
              THEN {c \in Calls : result[c]}
              ELSE Calls, "event")
  /\ UNCHANGED <<phase, result, batched, copy, wrote, late, file, edits, claude, session>>

\* Claude Code exits normally. A call still waiting can't run any more.
SessionEnd ==
  /\ Live
  /\ phase' = [c \in Calls |->
                 IF phase[c] \in {"asking", "approved"} THEN "aborted" ELSE phase[c]]
  /\ CloseAll(Calls, "event")
  /\ session' = "ended" /\ claude' = "gone"
  /\ UNCHANGED <<result, batched, copy, wrote, late, file, edits, turn>>

Crash ==
  /\ Live
  /\ phase' = [c \in Calls |->
                 IF phase[c] \in {"asking", "approved"} THEN "aborted" ELSE phase[c]]
  /\ claude' = "gone"
  /\ UNCHANGED <<result, batched, record, copy, wrote, trusted, late, file, edits, turn, session>>

\* A later Claude Code session starts (or gc or undo runs).
NextSession ==
  /\ claude = "gone" /\ session # "next"
  /\ session' = "next"
  /\ IF GoneSweep THEN CloseAll(Calls, "event") ELSE UNCHANGED <<record, trusted>>
  /\ UNCHANGED <<phase, result, batched, copy, wrote, late, file, edits, turn, claude>>

\* ---------------------------------------------------------------- the person

PersonEdits ==
  /\ session = "open" /\ edits < MaxEdits
  /\ file' = file + 1 /\ edits' = edits + 1
  /\ late' = [c \in Calls |->
                late[c] \/ (record[c] = "open" /\ ~CanReport(c))]
  /\ UNCHANGED <<phase, result, batched, record, copy, wrote, trusted, turn, claude, session>>

Done == session = "next" /\ UNCHANGED vars

Next ==
  \/ \E c \in Calls :
       \/ PreToolUse(c) \/ Approve(c) \/ Reject(c) \/ Refuse(c) \/ Write(c)
       \/ PostToolUse(c) \/ PostToolUseLost(c) \/ PostToolBatch(c)
       \/ PostToolBatchLost(c)
  \/ Stop \/ SubagentStop \/ UserPromptSubmit \/ SessionEnd \/ Crash
  \/ NextSession \/ PersonEdits \/ Done

Spec == Init /\ [][Next]_vars

\* ---------------------------------------------------------------- rules

\* A copy is never dropped while its call could still write.
NeverDropWhileWritable == \A c \in Calls : record[c] = "dropped" => ~Writable(c)

\* Every write the tool made has its old version journaled.
EveryWriteIsKept == \A c \in Calls : wrote[c] => record[c] # "dropped"

\* A plain undo takes back only a write that the tool made, and never a change
\* that the person made after Claude Code's last chance to report the call.
YourLateEditsStayYours == \A c \in Calls : trusted[c] => wrote[c] /\ ~late[c]

\* Once Claude Code is gone and a later session has started, nothing is open.
NothingLeftOpen == session = "next" => \A c \in Calls : record[c] # "open"

TypeOK ==
  /\ phase \in [Calls -> {"idle", "asking", "approved", "written", "reported",
                          "rejected", "refused", "aborted"}]
  /\ trusted \in [Calls -> BOOLEAN] /\ late \in [Calls -> BOOLEAN]
  /\ record \in [Calls -> {"none", "open", "journaled", "dropped"}]
  /\ turn \in {"busy", "ended"} /\ claude \in {"alive", "gone"}
  /\ session \in {"open", "ended", "next"}
=============================================================================
