(* app-guard: run a leaky app, warn or restart it when its memory stays over a limit.
   Stdlib + unix only. *)
open Printf

type action = Trim | Notify | Restart

let trim_mb = ref 0 and notify_mb = ref 0 and restart_mb = ref 0 and sustain = ref 30 and every = ref 5 and respawn = ref 0
let events = ref false and stop_file = ref ""
let adaptive = ref false and auto_restart = ref false
let attach_name = ref "" and attach_pid = ref 0
let baseline_mb = ref 0 and restart_cmd = ref ""
let warmup_sec = ref 180
let growth_mb = ref 150 and trend_mb = ref 50
let cooldown_sec = ref 300

let usage = "app-guard [--trim MB] [--notify MB] [--restart MB] [--for SEC] [--every SEC] [--respawn N] [--events] [--stop-file PATH] | [--adaptive [--auto-restart] [--attach-name NAME] [--attach-pid N] [--baseline MB] [--restart-command CMD] [--warmup SEC] [--growth-mb MB] [--trend-mb MB] [--cooldown SEC]] -- [CMD [ARGS...]]"

let specs =
  [ "--trim", Arg.Set_int trim_mb, "MB  trim the working set when memory stays above MB (Windows only)";
    "--notify", Arg.Set_int notify_mb, "MB  warn when memory stays above MB";
    "--restart", Arg.Set_int restart_mb, "MB  restart the app when memory stays above MB";
    "--for", Arg.Set_int sustain, "SEC  how long it must stay above (default 30)";
    "--every", Arg.Set_int every, "SEC  polling interval (default 5)";
    "--respawn", Arg.Set_int respawn, "N  restart the app when it crashes, give up after N crashes in a row (default 0: off)";
    "--events", Arg.Set events, "   write machine-readable AG|KIND|MESSAGE lines to stdout";
    "--stop-file", Arg.Set_string stop_file, "PATH  shut down gracefully when this file appears";
    "--adaptive", Arg.Set adaptive, "   learn normal memory use and trim only on sustained growth";
    "--auto-restart", Arg.Set auto_restart, "   allow adaptive mode to restart (opt-in)";
    "--attach-name", Arg.Set_string attach_name, "NAME  watch an already-running app by exe name";
    "--attach-pid", Arg.Set_int attach_pid, "N  watch an already-running process and its children";
    "--baseline", Arg.Set_int baseline_mb, "MB  seed the learned baseline";
    "--restart-command", Arg.Set_string restart_cmd, "CMD  saved command used for an adaptive restart";
    "--warmup", Arg.Set_int warmup_sec, "SEC  adaptive learning period before any action (default 180)";
    "--growth-mb", Arg.Set_int growth_mb, "MB  extra growth above baseline that counts (default 150)";
    "--trend-mb", Arg.Set_int trend_mb, "MB  sustained trend that counts (default 50)";
    "--cooldown", Arg.Set_int cooldown_sec, "SEC  minimum time between adaptive actions (default 300)" ]

let log fmt =
  ksprintf (fun s ->
      let t = Unix.localtime (Unix.time ()) in
      eprintf "[%02d:%02d:%02d] %s\n%!" t.tm_hour t.tm_min t.tm_sec s) fmt

(* Machine-readable events for a front-end (tray app). Human logs stay on stderr. *)
let event kind fmt =
  if !events then ksprintf (fun s -> printf "AG|%s|%s\n%!" kind s) fmt
  else ifprintf () fmt

let read_cmd cmd =
  let ic = Unix.open_process_in cmd in
  let rec go acc = match input_line ic with l -> go (l :: acc) | exception End_of_file -> List.rev acc in
  let ls = go [] in
  ignore (Unix.close_process_in ic);
  ls

let digits s =
  String.to_seq s |> Seq.filter (fun c -> c >= '0' && c <= '9') |> String.of_seq |> int_of_string_opt

let cmd = ref [||]

(* exe name of the app, e.g. "Nzxt.exe": on Windows every process with this name counts (Electron children included) *)
let image () =
  let b =
    if !attach_name <> "" then Filename.basename !attach_name
    else if Array.length !cmd > 0 then Filename.basename !cmd.(0)
    else "app"
  in
  if Sys.win32 && Filename.extension b = "" then b ^ ".exe" else b

(* Resident memory in MB: the process plus all its children (Electron keeps the leak in them). *)
let rss_mb pid =
  if Sys.win32 then
    (* shortcut: matches by exe name, so it also counts unrelated copies of the same exe *)
    let kb l =
      match List.rev (String.split_on_char '"' l) with _ :: kb :: _ -> digits kb | _ -> None
    in
    match List.filter_map kb (read_cmd (sprintf "tasklist /FI \"IMAGENAME eq %s\" /FO CSV /NH" (image ()))) with
    | [] -> None
    | kbs -> Some (List.fold_left ( + ) 0 kbs / 1024)
  else
    let rows =
      read_cmd "ps -A -o pid=,ppid=,rss=" |> List.filter_map (fun l ->
          match String.split_on_char ' ' l |> List.filter (( <> ) "") |> List.map int_of_string_opt with
          | [ Some p; Some pp; Some kb ] -> Some (p, pp, kb)
          | _ -> None)
    in
    let rec total p =
      List.fold_left
        (fun acc (q, pp, kb) -> if q = p then acc + kb else if pp = p then acc + total q else acc)
        0 rows
    in
    if List.exists (fun (p, _, _) -> p = pid) rows then Some (total pid / 1024) else None

(* Windows only: EmptyWorkingSet on every process of the app. There is no equivalent on Linux/macOS. *)
let trim () =
  if Sys.win32 then
    ignore
      (Sys.command
         (sprintf
            {|powershell -nop -c "Add-Type -Name M -Namespace W -MemberDefinition '[DllImport(\"psapi.dll\")] public static extern bool EmptyWorkingSet(IntPtr h);'; foreach($p in Get-Process -Name '%s' -ea 0){[void][W.M]::EmptyWorkingSet($p.Handle)}"|}
            (Filename.remove_extension (image ()))))
  else log "trim is not available on this platform; notifying only"

(* Adaptive mode: learn the app's normal working set, then act only on sustained growth.
   Samples cover the last ten minutes; a 3-minute warm-up and a five-minute cooldown stop us
   from reacting to startup spikes or trimming the same app repeatedly. *)
let samples = ref []                    (* (time, mb), newest first *)
let baseline = ref 0.
let warmup_until = ref 0.
let growth_since = ref None
let last_action = ref 0.
let action_count = ref 0
let window_start = ref 0.

let average xs =
  if xs = [] then 0. else List.fold_left ( +. ) 0. xs /. float_of_int (List.length xs)

let adaptive_init now mb =
  baseline := (if !baseline_mb > 0 then float_of_int !baseline_mb else float_of_int mb);
  warmup_until := now +. float_of_int !warmup_sec;
  samples := [];
  growth_since := None;
  last_action := 0.;
  window_start := now;
  event "baseline" "learned baseline %d MB" (int_of_float !baseline)

let adaptive_step now mb =
  if !baseline = 0. then adaptive_init now mb;
  let mb_f = float_of_int mb in
  samples := List.filter (fun (t, _) -> now -. t <= 600.) ((now, mb) :: !samples);
  let kept = ref [] and n = ref 0 in
  List.iter (fun s -> if !n < 30 then (kept := s :: !kept; incr n)) !samples;
  samples := List.rev !kept;
  if now < !warmup_until then (
    if mb_f < !baseline then baseline := mb_f;
    None)
  else begin
    let vals = List.map (fun (_, mb) -> float_of_int mb) !samples in
    let len = List.length vals in
    let half = max 1 (len / 2) in
    let recent = average (List.filteri (fun i _ -> i < half) vals) in
    let older =
      if len >= 3 then average (List.filteri (fun i _ -> i >= half && i < 2 * half) vals)
      else recent
    in
    let trend = recent -. older in
    let threshold = max (float_of_int !growth_mb) (!baseline *. 0.25) in
    if now -. !window_start > 3600. then (action_count := 0; window_start := now);
    if mb_f > !baseline +. threshold && trend > float_of_int !trend_mb then begin
      growth_since := Some (Option.value !growth_since ~default:now);
      let held = now -. Option.get !growth_since >= float_of_int !sustain in
      let cooled = now -. !last_action >= float_of_int !cooldown_sec in
      if held && cooled && !action_count < 4 then begin
        incr action_count;
        last_action := now;
        growth_since := None;
        (* Opt-in restart is the first action: an attached app cannot always be
           trimmed effectively, and a fresh process often clears the growth. *)
        if !auto_restart then Some "restart" else Some "trim"
      end else None
    end else begin
      growth_since := None;
      if trend <= float_of_int !trend_mb && mb_f < !baseline +. 100. then begin
        let next = !baseline *. 0.9 +. mb_f *. 0.1 in
        if abs_float (next -. !baseline) > 20. then begin
          baseline := next;
          event "baseline" "learned baseline %d MB" (int_of_float !baseline)
        end
      end;
      None
    end
  end

let reset_adaptive () =
  samples := [];
  growth_since := None;
  action_count := 0;
  baseline := 0.;
  last_action := 0.

(* Find a running process by its short name on Unix. Windows tracks by exe name instead. *)
let find_pid name =
  if Sys.win32 then 0
  else
    let rows =
      read_cmd "ps -A -o pid=,comm=" |> List.filter_map (fun l ->
          match String.split_on_char ' ' (String.trim l) |> List.filter (( <> ) "") with
          | p :: c :: _ -> (match int_of_string_opt p with Some n -> Some (n, c) | None -> None)
          | _ -> None)
    in
    match List.find_opt (fun (_, c) -> Filename.basename c = name) rows with
    | Some (p, _) -> p
    | None -> 0

let current = ref 0

let spawn () =
  if !restart_cmd <> "" then (
    (* Attached apps have no launch command of ours. Re-run the command saved when
       the app was added, detached from this process, then re-discover the pid. *)
    if Sys.win32 then ignore (Sys.command (sprintf "start \"\" %s" !restart_cmd))
    else ignore (Sys.command (sprintf "(%s) >/dev/null 2>&1 &" !restart_cmd));
    Unix.sleep 2;
    let pid = find_pid (image ()) in
    log "restarted %s from its saved command" (image ());
    event "start" "restarted %s from its saved command" (image ());
    current := pid;
    pid)
  else (
    if Array.length !cmd = 0 then (log "no command available to restart"; exit 2);
    let pid = Unix.create_process !cmd.(0) !cmd Unix.stdin Unix.stdout Unix.stderr in
    log "started %s (pid %d)" !cmd.(0) pid;
    event "start" "started %s (pid %d)" !cmd.(0) pid;
    current := pid;
    pid)

(* Ask nicely first, force after [force]. Windows has no SIGTERM, so use taskkill by exe name (/T = with children). *)
let stop pid ~force =
  if Sys.win32 then ignore (Sys.command (sprintf "taskkill %s/T /IM \"%s\" >nul 2>&1" (if force then "/F " else "") (image ())))
  else try Unix.kill pid (if force then Sys.sigkill else Sys.sigterm) with Unix.Unix_error _ -> ()

let restart pid =
  stop pid ~force:false;
  let rec wait n =
    match (try Unix.waitpid [ Unix.WNOHANG ] pid with Unix.Unix_error _ -> (pid, Unix.WEXITED 0)) with
    | 0, _ when n > 0 -> Unix.sleep 1; wait (n - 1)
    | 0, _ -> stop pid ~force:true; (try ignore (Unix.waitpid [] pid) with Unix.Unix_error _ -> ())
    | _ -> ()
  in
  wait 10;
  spawn ()

(* [over] holds, per rule, since when memory has been above its limit. Returns the new state and the actions now due. *)
let step now mb rules over =
  let over = List.map2 (fun (limit, _) s -> if mb > limit then Some (Option.value s ~default:now) else None) rules over in
  let fires = List.map (function Some t -> now -. t >= float !sustain | None -> false) over in
  let due = List.filter_map (fun ((_, a), f) -> if f then Some a else None) (List.combine rules fires) in
  (List.map2 (fun s f -> if f then None else s) over fires, due)

let () =
  let rec split acc = function "--" :: r -> (List.rev acc, r) | x :: r -> split (x :: acc) r | [] -> (List.rev acc, []) in
  let opts, rest = split [] (Array.to_list Sys.argv) in
  (try Arg.parse_argv (Array.of_list opts) specs ignore usage
   with Arg.Bad m | Arg.Help m -> prerr_string m; exit 2);
  if !trim_mb > 0 && not Sys.win32 then (prerr_endline "--trim only works on Windows, ignoring it"; trim_mb := 0);
  let rules = List.filter (fun (mb, _) -> mb > 0) [ (!trim_mb, Trim); (!notify_mb, Notify); (!restart_mb, Restart) ] in
  let attaching = !attach_name <> "" || !attach_pid > 0 in
  if (not attaching && rest = []) || (rules = [] && !respawn = 0 && not !adaptive) then (prerr_endline usage; exit 2);
  if !auto_restart && not attaching && rest = [] then (prerr_endline usage; exit 2);
  cmd := Array.of_list rest;
  let idle = List.map (fun _ -> None) rules in
  (* Ctrl-C / SIGTERM / stop file: close the app too, so it is never left running unsupervised.
     Some apps ignore a polite close (especially Windows console apps), so follow with a forced stop. *)
  let bye _ =
    (* Attached Windows apps are tracked by name with pid 0, so they still need stopping. *)
    if !current > 0 || !attach_name <> "" then (
      stop !current ~force:false;
      Unix.sleep 1;
      stop !current ~force:true;
      try ignore (Unix.waitpid [] !current) with Unix.Unix_error _ -> ());
    event "stop" "app-guard stopped";
    exit 0
  in
  List.iter (fun sg -> try Sys.set_signal sg (Sys.Signal_handle bye) with Invalid_argument _ -> ()) [ Sys.sigint; Sys.sigterm ];
  (* Windows: the process we started may hand off to another one (single-instance apps, launchers) and exit.
     Then we keep watching the app by exe name instead of by pid. Attached apps are always followed
     this way: they were not our children, so waitpid cannot be used. *)
  let detached = ref attaching in
  if attaching then (
    current := (if !attach_pid > 0 then !attach_pid else find_pid (image ()));
    log "attached to %s (pid %d)" (image ()) !current;
    event "start" "attached to %s (pid %d)" (image ()) !current);
  let rec loop pid started crashes over =
    Unix.sleep !every;
    (* A front-end asks for a clean shutdown by creating this file. *)
    if !stop_file <> "" && Sys.file_exists !stop_file then bye ();
    let exited =
      if !detached then None
      else match Unix.waitpid [ Unix.WNOHANG ] pid with 0, _ -> None | _, st -> Some st
    in
    match exited with
    | Some status when not (Sys.win32 && rss_mb pid <> None) ->
      let code = match status with Unix.WEXITED n -> n | _ -> 1 in
      log "app exited with code %d" code;
      event "exit" "app exited with code %d" code;
      if code = 0 || !respawn = 0 then exit code;
      let now = Unix.gettimeofday () in
      (* a run that lasted over a minute was not a crash loop: start counting again *)
      let crashes = if now -. started > 60. then 1 else crashes + 1 in
      if crashes > !respawn then (
        log "crashed %d times in a row, giving up" crashes;
        event "giveup" "crashed %d times in a row, giving up" crashes;
        exit code);
      let wait = min 30 (1 lsl crashes) in
      log "respawning in %ds (crash %d of %d)" wait crashes !respawn;
      event "respawn" "respawning in %ds (crash %d of %d)" wait crashes !respawn;
      Unix.sleep wait;
      loop (spawn ()) (Unix.gettimeofday ()) crashes idle
    | _ ->
      if exited <> None && not !detached then (
        detached := true;
        log "started process ended but %s is still running: following it by name" (image ());
        event "detach" "%s is still running: following it by name" (image ()));
      (match rss_mb pid with
       | None ->
         if !detached then (
           log "%s is no longer running" (image ());
           event "stop" "%s is no longer running" (image ());
           exit 0)
         else loop pid started crashes over
       | Some mb ->
         let now = Unix.gettimeofday () in
         event "status" "%d" mb;
         let adaptive_action = if !adaptive then adaptive_step now mb else None in
         (match adaptive_action with
          | Some "restart" ->
            log "%d MB is leak-shaped growth: restarting %s" mb (image ());
            event "restart" "%d MB is leak-shaped growth: restarting %s" mb (image ());
            let next = restart pid in
            reset_adaptive ();
            detached := attaching;
            loop next (Unix.gettimeofday ()) 0 idle
          | Some _ ->
            samples := [];
            growth_since := None;
            if Sys.win32 then (
              log "%d MB is leak-shaped growth: trimming %s" mb (image ());
              event "trim" "%d MB is leak-shaped growth: trimming %s" mb (image ());
              trim ())
            else (
              log "WARN %d MB is leak-shaped growth; trimming is not available here" mb;
              event "warn" "%d MB is leak-shaped growth; trimming is not available here" mb);
            loop pid started crashes over
          | None ->
            let over, due = step now mb rules over in
         if List.mem Restart due then (
           log "%d MB over the restart limit for %ds: restarting" mb !sustain;
           event "restart" "%d MB over the restart limit for %ds: restarting" mb !sustain;
           let pid = restart pid in
           detached := false;
           loop pid (Unix.gettimeofday ()) 0 idle)
         else (
           List.iter
             (function
               | Trim ->
                 log "%d MB over the trim limit for %ds: trimming" mb !sustain;
                 event "trim" "%d MB over the trim limit for %ds: trimming" mb !sustain;
                 trim ()
               | Notify ->
                 log "WARN %d MB over the notify limit for %ds" mb !sustain;
                 event "warn" "%d MB over the notify limit for %ds" mb !sustain
               | Restart -> ())
             due;
           loop pid started crashes over)))
  in
  loop (if attaching then !current else spawn ()) (Unix.gettimeofday ()) 0 idle
