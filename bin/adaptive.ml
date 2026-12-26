type trend = Flat | Rising | Spike

let classify ~baseline ~current ~growth_mb ~trend_mb ~sample_count ~window_change ~rising_windows =
  let threshold = max growth_mb (baseline / 4) in
  if current <= baseline + threshold then
    Flat
  else if sample_count < 4 || window_change <= trend_mb || rising_windows < 2 then
    Spike
  else
    Rising

let name = function
  | Flat -> "flat"
  | Rising -> "rising"
  | Spike -> "spike"