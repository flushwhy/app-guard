let check name expected actual =
  if expected <> actual then failwith (name ^ " returned the wrong trend")

let () =
  check "steady memory" Adaptive.Flat
    (Adaptive.classify ~baseline:400 ~current:450 ~growth_mb:150 ~trend_mb:50 ~sample_count:8 ~window_change:10 ~rising_windows:0);
  check "brief spike" Adaptive.Spike
    (Adaptive.classify ~baseline:400 ~current:900 ~growth_mb:150 ~trend_mb:50 ~sample_count:8 ~window_change:300 ~rising_windows:1);
  check "sustained drift" Adaptive.Rising
    (Adaptive.classify ~baseline:400 ~current:900 ~growth_mb:150 ~trend_mb:50 ~sample_count:8 ~window_change:300 ~rising_windows:3);
  print_endline "ADAPTIVE UNIT TESTS PASSED"