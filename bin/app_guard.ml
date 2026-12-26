(* app-guard: run a leaky app, warn or restart it when its memory stays over a limit.
   Stdlib + unix only. *)
open Printf

type action = Trim | Notify | Restart

(* Manual mode: fixed limits. *)
let trim_mb = ref 0
let notify_mb = ref 0
let restart_mb = ref 0
let sustain = ref 30
let every = ref 5
let respawn = ref 0

(* Front-end integration. *)
let events = ref false
let stop_file = ref ""

(* Adaptive mode: attach to an app and learn its normal memory use. *)
let adaptive = ref false
let auto_restart = ref false
let attach_name = ref ""
let attach_pid = ref 0
let baseline_mb = ref 0
let restart_cmd = ref ""
let warmup_sec = ref 180
let growth_mb = ref 150
let trend_mb = ref 50
let cooldown_sec = ref 300

let usage =
  "app-guard [--trim MB] [--notify MB] [--restart MB] [--for SEC] [--every SEC] "
  ^ "[--respawn N] [--events] [--stop-file PATH] | "
  ^ "[--adaptive [--auto-restart] [--attach-name NAME] [--attach-pid N] "
  ^ "[--baseline MB] [--restart-command CMD] [--warmup SEC] [--growth-mb MB] "
  ^ "[--trend-mb MB] [--cooldown SEC]] -- [CMD [ARGS...]]"

let specs =
  [ "--trim", Arg.Set_int trim_mb,
    "MB  trim the working set when memory stays above MB (Windows only)";
    "--notify", Arg.Set_int notify_mb,
    "MB  warn when memory stays above MB";
    "--restart", Arg.Set_int restart_mb,
    "MB  restart the app when memory stays above MB";
    "--for", Arg.Set_int sustain,
    "SEC  how long it must stay above (default 30)";
    "--every", Arg.Set_int every,
    "SEC  polling interval (default 5)";
    "--respawn", Arg.Set_int respawn,
    "N  restart the app when it crashes, give up after N crashes in a row (default 0: off)";
    "--events", Arg.Set events,
    "   write machine-readable AG|KIND|MESSAGE lines to stdout";
    "--stop-file", Arg.Set_string stop_file,
    "PATH  shut down gracefully when this file appears";
    "--adaptive", Arg.Set adaptive,
    "   learn normal memory use and trim only on sustained growth";
    "--auto-restart", Arg.Set auto_restart,
    "   allow adaptive mode to restart (opt-in)";
    "--attach-name", Arg.Set_string attach_name,
    "NAME  watch an already-running app by exe name";
    "--attach-pid", Arg.Set_int attach_pid,
    "N  watch an already-running process and its children";
    "--baseline", Arg.Set_int baseline_mb,
    "MB  seed the learned baseline";
    "--restart-command", Arg.Set_string restart_cmd,
    "CMD  saved command used for an adaptive restart";
    "--warmup", Arg.Set_int warmup_sec,
    "SEC  adaptive learning period before any action (default 180)";
    "--growth-mb", Arg.Set_int growth_mb,
    "MB  extra growth above baseline that counts (default 150)";
    "--trend-mb", Arg.Set_int trend_mb,
    "MB  sustained trend that counts (default 50)";
    "--cooldown", Arg.Set_int cooldown_sec,
    "SEC  minimum time between adaptive actions (default 300)" ]

(* Human-readable log lines go to stderr. *)
let log fmt =
  ksprintf
    (fun text ->
      let time = Unix.localtime (Unix.time ()) in
      eprintf "[%02d:%02d:%02d] %s\n%!"
        time.tm_hour time.tm_min time.tm_sec text)
    fmt

(* Machine-readable events for the tray front-end go to stdout. *)
let event kind fmt =
  if !events then
    ksprintf (fun text -> printf "AG|%s|%s\n%!" kind text) fmt
  else
    ifprintf () fmt

(* Run a shell command and collect its output lines. *)
let read_cmd command =
  let input = Unix.open_process_in command in
  let rec collect lines =
    match input_line input with
    | line -> collect (line :: lines)
    | exception End_of_file -> List.rev lines
  in
  let lines = collect [] in
  ignore (Unix.close_process_in input);
  lines

(* Keep only the digits in a string, for parsing sizes from tasklist output. *)
let digits text =
  text
  |> String.to_seq
  |> Seq.filter (fun character -> character >= '0' && character <= '9')
  |> String.of_seq
  |> int_of_string_opt

let cmd = ref [||]

(* Short executable name, for example "NZXT CAM.exe".
   On Windows, every process with this name counts, including Electron children. *)
let image () =
  let base_name =
    if !attach_name <> "" then
      Filename.basename !attach_name
    else if Array.length !cmd > 0 then
      Filename.basename !cmd.(0)
    else
      "app"
  in
  if Sys.win32 && Filename.extension base_name = "" then
    base_name ^ ".exe"
  else
    base_name

(* Resident memory in MB: the process plus all its children (Electron keeps the leak in them). *)
let rss_mb pid =
  if Sys.win32 then begin
    (* Matching by name also counts unrelated copies of the same executable. *)
    let kilobytes line =
      match List.rev (String.split_on_char '"' line) with
      | _ :: value :: _ -> digits value
      | _ -> None
    in
    let command =
      sprintf "tasklist /FI \"IMAGENAME eq %s\" /FO CSV /NH" (image ())
    in
    let sizes = List.filter_map kilobytes (read_cmd command) in
    match sizes with
    | [] -> None
    | values -> Some (List.fold_left ( + ) 0 values / 1024)
  end else begin
    let rows =
      read_cmd "ps -A -o pid=,ppid=,rss="
      |> List.filter_map (fun line ->
             match
               String.split_on_char ' ' line
               |> List.filter (( <> ) "")
               |> List.map int_of_string_opt
             with
             | [ Some child; Some parent; Some size ] -> Some (child, parent, size)
             | _ -> None)
    in
    let rec total parent =
      List.fold_left
        (fun sum (child, row_parent, size) ->
          if child = parent then sum + size
          else if row_parent = parent then sum + total child
          else sum)
        0 rows
    in
    if List.exists (fun (row_pid, _, _) -> row_pid = pid) rows then
      Some (total pid / 1024)
    else
      None
  end

(* Windows only: call EmptyWorkingSet for every process of the app.
   Linux and macOS have no safe external equivalent, so they notify only. *)
let trim () =
  if Sys.win32 then
    (* The printf format must stay a literal, so this command is one long line. *)
    ignore
      (Sys.command
         (sprintf
            {|powershell -nop -c "Add-Type -Name M -Namespace W -MemberDefinition '[DllImport(\"psapi.dll\")] public static extern bool EmptyWorkingSet(IntPtr h);'; foreach($p in Get-Process -Name '%s' -ea 0){[void][W.M]::EmptyWorkingSet($p.Handle)}"|}
            (Filename.remove_extension (image ()))))
  else
    log "trim is not available on this platform; notifying only"

(* Adaptive mode: learn the app's normal working set, then act only on sustained growth.
   Samples cover the last ten minutes; a 3-minute warm-up and a five-minute cooldown stop us
   from reacting to startup spikes or trimming the same app repeatedly. *)
(* Each sample is a pair: (time, megabytes). Newest samples come first. *)
let samples = ref []
let baseline = ref 0.
let warmup_until = ref 0.
let growth_since = ref None
let last_action = ref 0.
let action_count = ref 0
let window_start = ref 0.
let adaptive_trend = ref Adaptive.Flat

let average values =
  if values = [] then
    0.
  else
    List.fold_left ( +. ) 0. values /. float_of_int (List.length values)

let adaptive_init now megabytes =
  let starting_baseline =
    if !baseline_mb > 0 then float_of_int !baseline_mb else float_of_int megabytes
  in
  baseline := starting_baseline;
  warmup_until := now +. float_of_int !warmup_sec;
  samples := [];
  growth_since := None;
  last_action := 0.;
  window_start := now;
  event "baseline" "learned baseline %d MB" (int_of_float !baseline)

let adaptive_step now megabytes =
  if !baseline = 0. then adaptive_init now megabytes;
  let megabytes_now = float_of_int megabytes in

  (* Keep ten minutes of samples, but no more than thirty points. *)
  samples :=
    List.filter (fun (sample_time, _) -> now -. sample_time <= 600.)
      ((now, megabytes) :: !samples);
  let kept_samples = ref [] and kept_count = ref 0 in
  List.iter
    (fun sample ->
      if !kept_count < 30 then (
        kept_samples := sample :: !kept_samples;
        incr kept_count))
    !samples;
  samples := List.rev !kept_samples;

  if now < !warmup_until then begin
    (* During warm-up, only let the baseline go down. *)
    if megabytes_now < !baseline then baseline := megabytes_now;
    adaptive_trend := Adaptive.Flat;
    None
  end else begin
    let values = List.map (fun (_, size) -> float_of_int size) !samples in
    let count = List.length values in
    let half = max 1 (count / 2) in
    let recent =
      average (List.filteri (fun position _ -> position < half) values)
    in
    let older =
      if count >= 3 then
        average
          (List.filteri
             (fun position _ -> position >= half && position < 2 * half)
             values)
      else
        recent
    in

    let trend = recent -. older in
    let rising_windows =
      let rec count_rises count = function
        | (_, newer) :: ((_, older) :: _ as rest) ->
          count_rises (if newer > older then count + 1 else count) rest
        | _ -> count
      in
      count_rises 0 (List.filteri (fun position _ -> position < 4) !samples)
    in
    let threshold = max (float_of_int !growth_mb) (!baseline *. 0.25) in
    adaptive_trend :=
      Adaptive.classify
        ~baseline:(int_of_float !baseline)
        ~current:megabytes
        ~growth_mb:!growth_mb
        ~trend_mb:!trend_mb
        ~sample_count:count
        ~window_change:(int_of_float trend)
        ~rising_windows;

    (* Start a new hour window for the four-action limit. *)
    if now -. !window_start > 3600. then begin
      action_count := 0;
      window_start := now
    end;

    if
      megabytes_now > !baseline +. threshold
      && !adaptive_trend = Adaptive.Rising
    then begin
      growth_since := Some (Option.value !growth_since ~default:now);
      let held_long_enough =
        now -. Option.get !growth_since >= float_of_int !sustain
      in
      let cooled_down = now -. !last_action >= float_of_int !cooldown_sec in

      if held_long_enough && cooled_down && !action_count < 4 then begin
        incr action_count;
        last_action := now;
        growth_since := None;

        (* Opt-in restart is the first action: a fresh process often clears
           growth more effectively than trimming the current one. *)
        if !auto_restart then Some "restart" else Some "trim"
      end else
        None
    end else begin
      growth_since := None;

      (* When memory settles, move the baseline slowly toward the new level. *)
      if
        trend <= float_of_int !trend_mb
        && megabytes_now < !baseline +. 100.
      then begin
        let new_baseline = !baseline *. 0.9 +. megabytes_now *. 0.1 in
        if abs_float (new_baseline -. !baseline) > 20. then begin
          baseline := new_baseline;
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

(* Find a running process by its short name on Unix.
   Windows tracks processes by executable name instead. *)
let find_pid name =
  if Sys.win32 then
    0
  else begin
    let rows =
      read_cmd "ps -A -o pid=,comm="
      |> List.filter_map (fun line ->
             match
               String.split_on_char ' ' (String.trim line)
               |> List.filter (( <> ) "")
             with
             | pid :: command :: _ ->
               (match int_of_string_opt pid with
                | Some number -> Some (number, command)
                | None -> None)
             | _ -> None)
    in
    match List.find_opt (fun (_, command) -> Filename.basename command = name) rows with
    | Some (pid, _) -> pid
    | None -> 0
  end

let current = ref 0

let spawn () =
  if !restart_cmd <> "" then begin
    (* An attached app has no launch command of ours. Re-run the command that was
       saved when the app was added, detached, then find its new process id. *)
    if Sys.win32 then
      ignore (Sys.command (sprintf "start \"\" %s" !restart_cmd))
    else
      ignore (Sys.command (sprintf "(%s) >/dev/null 2>&1 &" !restart_cmd));
    Unix.sleep 2;
    let pid = find_pid (image ()) in
    log "restarted %s from its saved command" (image ());
    event "start" "restarted %s from its saved command" (image ());
    current := pid;
    pid
  end else begin
    if Array.length !cmd = 0 then begin
      log "no command available to restart";
      exit 2
    end;
    let pid =
      Unix.create_process !cmd.(0) !cmd Unix.stdin Unix.stdout Unix.stderr
    in
    log "started %s (pid %d)" !cmd.(0) pid;
    event "start" "started %s (pid %d)" !cmd.(0) pid;
    current := pid;
    pid
  end

(* Ask the app to close first, then force it after one second.
   Windows has no SIGTERM, so taskkill is used by executable name (/T includes children). *)
let stop pid ~force =
  if Sys.win32 then
    let option = if force then "/F " else "" in
    let command = sprintf "taskkill %s/T /IM \"%s\" >nul 2>&1" option (image ()) in
    ignore (Sys.command command)
  else
    try Unix.kill pid (if force then Sys.sigkill else Sys.sigterm)
    with Unix.Unix_error _ -> ()

let restart pid =
  stop pid ~force:false;
  let rec wait seconds_left =
    let status =
      try Unix.waitpid [ Unix.WNOHANG ] pid
      with Unix.Unix_error _ -> (pid, Unix.WEXITED 0)
    in
    match status with
    | 0, _ when seconds_left > 0 ->
      Unix.sleep 1;
      wait (seconds_left - 1)
    | 0, _ ->
      stop pid ~force:true;
      (try ignore (Unix.waitpid [] pid) with Unix.Unix_error _ -> ())
    | _ -> ()
  in
  wait 10;
  spawn ()

(* [over] records, for each manual rule, since when memory has been above its limit.
   Returns the updated state and the list of actions that are due now. *)
let step now mb rules over =
  let over =
    List.map2
      (fun (limit, _) since ->
        if mb > limit then Some (Option.value since ~default:now) else None)
      rules over
  in
  let fires =
    List.map
      (function Some since -> now -. since >= float !sustain | None -> false)
      over
  in
  let due =
    List.filter_map
      (fun ((_, action), fired) -> if fired then Some action else None)
      (List.combine rules fires)
  in
  (List.map2 (fun since fired -> if fired then None else since) over fires, due)

let () =
  (* Split arguments at "--": options first, then the command to run. *)
  let rec split accumulated = function
    | "--" :: rest -> (List.rev accumulated, rest)
    | option :: rest -> split (option :: accumulated) rest
    | [] -> (List.rev accumulated, [])
  in
  let options, rest = split [] (Array.to_list Sys.argv) in

  (try Arg.parse_argv (Array.of_list options) specs ignore usage
   with
   | Arg.Bad message -> prerr_string message; exit 2
   | Arg.Help message -> prerr_string message; exit 2);

  if !trim_mb > 0 && not Sys.win32 then begin
    prerr_endline "--trim only works on Windows, ignoring it";
    trim_mb := 0
  end;

  let rules =
    List.filter (fun (limit, _) -> limit > 0)
      [ (!trim_mb, Trim); (!notify_mb, Notify); (!restart_mb, Restart) ]
  in
  let attaching = !attach_name <> "" || !attach_pid > 0 in

  if (not attaching && rest = []) || (rules = [] && !respawn = 0 && not !adaptive) then begin
    prerr_endline usage;
    exit 2
  end;
  if !auto_restart && not attaching && rest = [] then begin
    prerr_endline usage;
    exit 2
  end;

  cmd := Array.of_list rest;
  let idle = List.map (fun _ -> None) rules in

  (* Ctrl-C, SIGTERM or a stop file: close the app too, so it is never left
     running without supervision. Some apps ignore a polite close, so follow
     with a forced stop one second later. *)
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
  let install_handler signal =
    try Sys.set_signal signal (Sys.Signal_handle bye)
    with Invalid_argument _ -> ()
  in
  List.iter install_handler [ Sys.sigint; Sys.sigterm ];

  (* On Windows, a launched app may hand off to another process and exit.
     We then follow it by executable name. Attached apps are always followed
     this way, because they were not started by us and waitpid cannot be used. *)
  let detached = ref attaching in
  if attaching then begin
    current := (if !attach_pid > 0 then !attach_pid else find_pid (image ()));
    log "attached to %s (pid %d)" (image ()) !current;
    event "start" "attached to %s (pid %d)" (image ()) !current
  end;
  let rec loop pid started crashes over =
    Unix.sleep !every;
    (* A front-end asks for a clean shutdown by creating this file. *)
    if !stop_file <> "" && Sys.file_exists !stop_file then bye ();
    let exited =
      if !detached then
        None
      else
        match Unix.waitpid [ Unix.WNOHANG ] pid with
        | 0, _ -> None
        | _, status -> Some status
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
         let adaptive_action = if !adaptive then adaptive_step now mb else None in
         let trend_name = if !adaptive then Adaptive.name !adaptive_trend else "flat" in
         event "status" "ram=%d baseline=%d trend=%s" mb (int_of_float !baseline) trend_name;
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
            if List.mem Restart due then begin
              log "%d MB over the restart limit for %ds: restarting" mb !sustain;
              event "restart" "%d MB over the restart limit for %ds: restarting" mb !sustain;
              let restarted_pid = restart pid in
              detached := false;
              loop restarted_pid (Unix.gettimeofday ()) 0 idle
            end else begin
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
              loop pid started crashes over
            end))
  in
  loop (if attaching then !current else spawn ()) (Unix.gettimeofday ()) 0 idle