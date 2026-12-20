//! Pure Stability Lab request, telemetry, evidence, and report contract.
use super::tdr_policy::{TdrState,TdrVerdict,CODE_UNKNOWN};
use serde_json::{json,Map,Value};
use std::collections::HashSet;

/// The additive, read-only `tdrPolicy` object carried by a run start, the live
/// status, the saved report and the registry catalog. `None` is the host that
/// wired no TDR source: it still publishes the full shape, with state
/// `unknown` and the fail-closed code, so a renderer gate never has to guess.
pub fn tdr_policy_view(verdict:Option<&TdrVerdict>)->Value {
    let Some(verdict)=verdict else {
        return json!({
            "state":TdrState::Unknown.as_str(),
            "code":CODE_UNKNOWN,
            "rebootPending":false,
            "effective":Value::Null,
            "observed":Value::Null,
            "reasons":["no TDR policy source is wired in this host"],
            "detail":"TDR policy cannot be assessed: no TDR policy source is wired in this host. Long-run tuning stays blocked until it can be assessed.",
        });
    };
    let values=|values:Option<super::tdr_policy::TdrValues>| values.map_or(Value::Null,|values| json!({
        "level":values.level,"delaySec":values.delay_sec,"ddiDelaySec":values.ddi_delay_sec,
    }));
    json!({
        "state":verdict.state.as_str(),
        "code":verdict.code,
        "rebootPending":verdict.reboot_pending,
        "effective":values(verdict.effective),
        "observed":values(verdict.observed),
        "reasons":verdict.reasons,
        "detail":verdict.detail,
    })
}

/// The one-line warning a surface shows when the policy is not safe. Absent
/// when the effective policy is safe; a safe-but-reboot-pending policy is
/// reported through `code` instead, exactly like the verdict.
pub fn tdr_policy_warning(verdict:Option<&TdrVerdict>)->Option<&'static str> {
    match verdict.map(|verdict| verdict.state) {
        Some(TdrState::Safe)=>None,
        Some(TdrState::Unsafe)=>
            Some("TDR policy is unsafe: Windows may reset the GPU driver while this run is in progress."),
        _=>Some("The TDR policy could not be assessed; treat this run as diagnostic only."),
    }
}

pub const STABILITY_SCHEMA_VERSION:u64=1;
pub const STABILITY_CADENCE_MIN_MS:u32=250;
pub const STABILITY_CADENCE_MAX_MS:u32=2000;
pub const STABILITY_CADENCE_DEFAULT_MS:u32=600;
pub const STABILITY_DURATION_MIN_SEC:u32=10;
pub const STABILITY_DURATION_MAX_SEC:u32=900;
pub const STABILITY_MAX_REPORTS:usize=50;

pub trait StabilityClock {fn now_ms(&self)->f64;fn now_iso(&self)->&str;}

fn js_trim(text:&str)->&str {text.trim_matches(|c:char|matches!(c,'\u{0009}'..='\u{000d}'|'\u{0020}'|'\u{00a0}'|'\u{1680}'|'\u{2000}'..='\u{200a}'|'\u{2028}'|'\u{2029}'|'\u{202f}'|'\u{205f}'|'\u{3000}'|'\u{feff}'))}
fn slice(text:&str,max:usize)->Result<String,String> {String::from_utf16(&text.encode_utf16().take(max).collect::<Vec<_>>()).map_err(|_|"JS UTF-16 truncation produced a lone surrogate; refusing lossy stability metadata".into())}
/// One-line, bounded workload error text for a persisted report. A driver
/// message can be multi-line or carry control characters, which would break a
/// report row and a log line; they are stripped before the 240-unit bound, the
/// same bound the run controller applies with `error_limit`.
fn clean_workload_error(text:&str)->Option<String> {
    let flattened:String=text.chars().filter(|ch|!ch.is_control()).collect();
    let trimmed=js_trim(&flattened);
    if trimmed.is_empty(){return None;}
    slice(trimmed,240).ok()
}
pub fn normalize_stable_device_key(value:&Value)->Option<String> {
    value.as_str().map(js_trim).filter(|s|(2..=512).contains(&s.encode_utf16().count())).map(str::to_owned)
}
pub(crate) fn js_number(value:Option<&Value>)->f64 {
    match value {
        None=>f64::NAN,Some(Value::Null)=>0.0,Some(Value::Bool(b))=>if *b{1.0}else{0.0},
        Some(Value::Number(n))=>n.as_f64().unwrap_or(f64::NAN),Some(Value::Object(_))=>f64::NAN,
        Some(Value::Array(items))=>js_number(Some(&Value::String(items.iter().map(|v|if v.is_null(){String::new()}else{js_string(v)}).collect::<Vec<_>>().join(",")))),
        Some(Value::String(s))=>{
            let s=js_trim(s);if s.is_empty(){return 0.0;}
            for (prefix,base) in [("0x",16),("0X",16),("0b",2),("0B",2),("0o",8),("0O",8)] {
                if let Some(digits)=s.strip_prefix(prefix){if digits.is_empty(){return f64::NAN;}let mut out=0.0;for ch in digits.chars(){let Some(digit)=ch.to_digit(base)else{return f64::NAN;};out=out*base as f64+digit as f64;}return out;}
            }
            // Number() recognizes Infinity exactly; Rust also accepts inf.
            if matches!(s,"Infinity"|"+Infinity"){return f64::INFINITY;}if s=="-Infinity"{return f64::NEG_INFINITY;}
            if s.to_ascii_lowercase().contains("inf"){return f64::NAN;}
            s.parse::<f64>().unwrap_or(f64::NAN)
        }
    }
}
fn js_string(value:&Value)->String {
    match value {
        Value::Null=>"null".into(),Value::Bool(b)=>b.to_string(),Value::String(s)=>s.clone(),Value::Object(_)=>"[object Object]".into(),
        Value::Array(items)=>items.iter().map(|v|if v.is_null(){String::new()}else{js_string(v)}).collect::<Vec<_>>().join(","),
        Value::Number(n)=>number_string(n.as_f64().unwrap()),
    }
}
fn number_string(number:f64)->String {
    if number==0.0{return "0".into();}
    if number.abs()>=1e21||number.abs()<1e-6 {
        let scientific=format!("{number:e}");let (mantissa,exponent)=scientific.split_once('e').unwrap();let exponent=exponent.parse::<i32>().unwrap();
        format!("{mantissa}e{}{exponent}",if exponent>=0{"+"}else{""})
    }else{number.to_string()}
}
fn finite(value:Option<&Value>)->Option<f64> {value.and_then(Value::as_f64).filter(|v|v.is_finite())}
fn numeric_or_zero(value:Option<&Value>)->f64 {let n=js_number(value);if n.is_nan()||n==0.0{0.0}else{n}}
fn js_round(n:f64)->f64 {if !n.is_finite(){return n;}let floor=n.floor();if n-floor<0.5{floor}else{floor+1.0}}
fn nullish<'a>(raw:&'a Value,fields:&[&str])->Option<&'a Value>{fields.iter().find_map(|key|raw.get(*key).filter(|v|!v.is_null()))}
fn is_object(value:&Value)->bool {value.is_object()||value.is_array()}
fn truthy(value:&Value)->bool {match value {Value::Null=>false,Value::Bool(b)=>*b,Value::Number(n)=>n.as_f64().is_some_and(|n|n!=0.0),Value::String(s)=>!s.is_empty(),_=>true}}
fn spread(value:&Value)->Map<String,Value> {match value{Value::Object(map)=>map.clone(),Value::Array(items)=>items.iter().enumerate().map(|(i,v)|(i.to_string(),v.clone())).collect(),_=>Map::new()}}

fn clamp(value:Option<&Value>,minimum:u32,maximum:u32)->Option<u32> {let n=js_number(value);n.is_finite().then(||js_round(n).clamp(minimum as f64,maximum as f64)as u32)}
/// A workload schedule seed: a positive whole number. Zero is refused rather
/// than silently remapped, so a caller typo cannot masquerade as seed 1.
pub fn normalize_schedule_seed(value:Option<&Value>)->Option<u64> {
    let value=value?;
    if let Some(seed)=value.as_u64() { return (seed>=1).then_some(seed); }
    let number=value.as_f64().filter(|n|n.is_finite()&&*n>=1.0&&n.fract()==0.0&&*n<=u64::MAX as f64)?;
    Some(number as u64)
}
pub fn clamp_cadence_ms(value:Option<&Value>)->Option<u32>{clamp(value,STABILITY_CADENCE_MIN_MS,STABILITY_CADENCE_MAX_MS)}
pub fn clamp_duration_sec(value:Option<&Value>)->Option<u32>{clamp(value,STABILITY_DURATION_MIN_SEC,STABILITY_DURATION_MAX_SEC)}
pub fn normalize_stability_request(payload:&Value)->Result<Value,String> {
    if !payload.is_object(){return Err("stability request must be an object".into());}
    let key=normalize_stable_device_key(&payload["deviceKey"]).ok_or("stability request requires a stable device key")?;
    let cadence=clamp_cadence_ms(payload.get("cadenceMs"));let duration=clamp_duration_sec(payload.get("durationSec"));
    let (Some(cadence),Some(duration))=(cadence,duration)else{return Err("stability cadence or duration is invalid".into());};
    // How many workload submissions run between render-integrity probes. A
    // VRAM step asks for a tight cadence; a long validation keeps the cheap one.
    // Only echo the probe cadence when the caller set one: the normalized
    // request shape stays byte-identical for existing payloads, and the runtime
    // defaults to 8 when the field is absent.
    let probe=payload.get("probeInterval").and_then(Value::as_u64)
        .or_else(||payload.get("probeInterval").and_then(Value::as_f64)
            .filter(|value|value.is_finite()&&*value>=1.0).map(|value|value.round() as u64))
        .map(|value|value.clamp(1,64));
    // What a non-passing run does to the tuning it started from. The target is
    // echoed always so the status/report contract has one shape; an unknown
    // value is refused instead of silently falling back to "none" (which would
    // leave a tuned card behind a failed validation).
    let on_abort=match payload.get("onAbort") {
        // Only an OMITTED field defaults. An explicit null is a present,
        // unsupported value and must not silently become "none".
        None=>"none",
        Some(Value::String(value)) if ["none","restore-lkg","reset-default"].contains(&value.as_str())=>value.as_str(),
        Some(_)=>return Err("stability abort target is invalid".into()),
    };
    let load_profile=match payload.get("loadProfile") {
        None=>"soak",
        Some(Value::String(value)) if ["soak","curve-sweep","autonomous"].contains(&value.as_str())=>value.as_str(),
        Some(_)=>return Err("stability load profile is invalid".into()),
    };
    // The autonomous schedule seed. Echoed only for an autonomous run or an
    // explicit caller value, so an omitted profile stays byte-identical.
    let schedule_seed=match payload.get("scheduleSeed") {
        None=>None,
        Some(value)=>Some(normalize_schedule_seed(Some(value)).ok_or("stability schedule seed is invalid")?),
    };
    // Only a real boolean opts a run into the validation gate; a string or a
    // number is not a claim that the caller understood the gate.
    let validation=payload.get("validation").and_then(Value::as_bool).unwrap_or(false);
    let mut normalized=json!({"deviceKey":key,"cadenceMs":cadence,"durationSec":duration,
        "onAbort":on_abort,"validation":validation,"loadProfile":load_profile});
    if let Some(probe)=probe { normalized["probeInterval"]=json!(probe); }
    if load_profile=="autonomous"||schedule_seed.is_some() {
        normalized["scheduleSeed"]=json!(schedule_seed.unwrap_or(1));
    }
    Ok(normalized)
}
pub fn normalize_timestamp_ms(value:Option<&Value>,fallback:Option<&Value>,clock:&impl StabilityClock)->f64 {
    let Some(n)=finite(value)else{return finite(fallback).unwrap_or_else(||clock.now_ms());};
    js_round(if n>0.0&&n<1e12{n*1000.0}else{n})
}
pub fn normalize_receipt_timestamp_ms(value:Option<&Value>,fallback:Option<&Value>,clock:&impl StabilityClock)->f64 {
    finite(value).or_else(||finite(fallback)).map(js_round).unwrap_or_else(||clock.now_ms())
}
pub fn normalize_stability_sample(input:&Value,now_ms:Option<&Value>,clock:&impl StabilityClock)->Result<Value,String> {
    let raw=if is_object(input){input}else{&Value::Null};
    let sample=raw.get("sample").filter(|v|is_object(v)).unwrap_or(raw);
    let fallback=now_ms.cloned().unwrap_or_else(||json!(clock.now_ms()));
    let source=normalize_timestamp_ms(nullish(sample,&["tMs","t","timestamp"]),Some(&fallback),clock);
    let received=normalize_receipt_timestamp_ms(nullish(raw,&["receivedAtMs","sampledAtMs"]),Some(&fallback),clock);
    let util=finite(sample.get("utilPct")).or_else(||finite(sample.get("gpuUtilPct")));
    let temp=finite(sample.get("tempC")).or_else(||finite(sample.get("temperatureC"))).or_else(||finite(sample.get("temperature")));
    let power=finite(sample.get("powerW")).or_else(||finite(sample.get("power")));
    let fps=raw.get("fpsSample").filter(|v|is_object(v)).and_then(|v|finite(v.get("fps")));
    let foreground=raw.get("foregroundProcess").filter(|v|is_object(v)).is_some_and(|v|v.get("exePath").is_some_and(truthy)||v.get("pid").is_some_and(truthy));
    let read_error=raw.get("readError").and_then(Value::as_str).filter(|s|!s.is_empty()).map(|s|slice(s,240)).transpose()?;
    let driver_error=raw.get("driverError")==Some(&Value::Bool(true))||sample.get("driverError")==Some(&Value::Bool(true));
    let mut normalized=spread(sample);normalized.insert("utilPct".into(),json!(util));normalized.insert("temperatureC".into(),json!(temp));normalized.insert("powerW".into(),json!(power));
    let mut out=json!({"sampledAtMs":received,"receivedAtMs":received,"sourceTimestampMs":source,"sample":normalized,"utilPct":util,"temperatureC":temp,"powerW":power,
        "fps":fps,"present":fps.is_some_and(|f|f>=30.0),"foreground":foreground,"readError":read_error,"driverError":driver_error});
    // Autonomous segment stamping, additive and only when the sampler carried
    // it: the segment a sample belongs to and how far into that segment it
    // landed. Absent stays absent, so legacy samples keep their exact shape.
    if let Some(mode)=sample.get("currentMode").and_then(Value::as_str).or_else(||raw.get("currentMode").and_then(Value::as_str)) {
        if let Ok(mode)=slice(mode,64) { out["currentMode"]=json!(mode); }
    }
    if let Some(elapsed)=finite(sample.get("segmentElapsedMs")).or_else(||finite(raw.get("segmentElapsedMs"))).filter(|v|*v>=0.0) {
        out["segmentElapsedMs"]=json!(elapsed);
    }
    Ok(out)
}
pub fn workload_evidence_of(counters:&Value)->bool {
    let count=numeric_or_zero(counters.get("sampleCount")).max(0.0);
    let util=numeric_or_zero(counters.get("utilEvidenceCount"));
    if counters.get("workloadActive")==Some(&Value::Bool(true))&&count>0.0&&util>0.0{return true;}
    if count==0.0{return false;}let required=(count*0.8).ceil();
    numeric_or_zero(counters.get("foregroundCount"))>0.0&&(numeric_or_zero(counters.get("presentEvidenceCount"))>=required||util>=required)
}
/// The whole-run outcome a segment-evidence array forces, in the existing
/// outcome vocabulary: any `fail` aborts, any other non-pass (including an
/// unrecognised verdict) is a warning, and an all-pass or absent array
/// forces nothing. Absent/empty is legacy: no segment claim was made.
pub fn segment_evidence_outcome(value:Option<&Value>)->Option<&'static str> {
    let rows=value?.as_array()?;
    if rows.is_empty() { return None; }
    if rows.iter().any(|row|row.get("verdict").and_then(Value::as_str)==Some("fail")) { return Some("aborted"); }
    if rows.iter().any(|row|row.get("verdict").and_then(Value::as_str)!=Some("pass")) { return Some("warning"); }
    None
}
fn profile_name(value:Option<&Value>)->&'static str {
    match value.and_then(Value::as_str) {
        Some("autonomous")=>"autonomous",
        Some("curve-sweep")=>"curve-sweep",
        _=>"soak",
    }
}
/// Largest integer a JS number represents exactly; copy-evidence counters
/// above it cannot round-trip, so the sanitizer nulls them.
const STABILITY_MAX_SAFE_INTEGER:u64=9_007_199_254_740_991;
fn safe_non_negative_integer(value:&Value)->Option<u64> {
    if let Some(integer)=value.as_u64() {
        return (integer<=STABILITY_MAX_SAFE_INTEGER).then_some(integer);
    }
    let number=value.as_f64()?;
    (number.is_finite()&&number>=0.0&&number.fract()==0.0&&number<9_007_199_254_740_992.0)
        .then_some(number as u64)
}
/// Whitelist one persisted segment-evidence row. Unknown verdicts become
/// `inconclusive` (never a pass) and unknown fields are dropped; a missing
/// numeric reading stays null instead of being zero-filled, so an idle or
/// burst segment that measured nothing cannot claim a check it never ran.
fn clean_segment_evidence(value:&Value)->Result<Option<Value>,String> {
    let Some(rows)=value.as_array() else { return Ok(None); };
    let num=|row:&Value,key:&str| finite(row.get(key)).filter(|n|*n>=0.0);
    let mut clean=Vec::new();
    for row in rows.iter().take(512) {
        if !row.is_object() { continue; }
        let mode=row.get("mode").and_then(Value::as_str).map(|m|slice(m,64)).transpose()?;
        let throttle_raw=row.get("throttleReasonsRaw").and_then(Value::as_u64)
            .filter(|raw|*raw<=u32::MAX as u64)
            .or_else(||finite(row.get("throttleReasonsRaw")).filter(|n|*n>=0.0&&*n<=u32::MAX as f64&&n.fract()==0.0).map(|n|n as u64));
        let throttle_seen=row.get("throttleSeen").and_then(Value::as_bool)
            .unwrap_or(throttle_raw.is_some_and(|raw|raw>0));
        let verdict=row.get("verdict").and_then(Value::as_str)
            .filter(|v|["pass","fail","inconclusive"].contains(v)).unwrap_or("inconclusive");
        let failing=row.get("failingGate").and_then(Value::as_str).map(|g|slice(g,80)).transpose()?;
        let artifact_checks=match row.get("artifactChecks") {
            Some(Value::Null)|None=>Value::Null,
            Some(other)=>finite(Some(other)).map(|n|json!(js_round(n).max(0.0) as u64)).unwrap_or(Value::Null),
        };
        let mut entry=json!({
            "mode":mode,
            "segmentIndex":num(row,"segmentIndex").map(|n|json!(js_round(n).max(0.0) as u64)),
            "dwellMs":num(row,"dwellMs"),
            "meanPowerW":num(row,"meanPowerW"),"maxPowerW":num(row,"maxPowerW"),
            "meanUtilPct":num(row,"meanUtilPct"),"maxUtilPct":num(row,"maxUtilPct"),
            "freqMinMhz":num(row,"freqMinMhz"),"freqMaxMhz":num(row,"freqMaxMhz"),
            "voltageMinV":num(row,"voltageMinV"),"voltageMaxV":num(row,"voltageMaxV"),
            "throttleReasonsRaw":throttle_raw,
            "throttleSeen":throttle_seen,
            "artifactChecks":artifact_checks,
            "uniqueBytesPerSec":num(row,"uniqueBytesPerSec"),
            "verdict":verdict,
            "failingGate":failing,
        });
        // Copy-engine diagnostics are opt-in per key: a legacy row without
        // them stays byte-identical, and explicit null stays null, never 0.
        if row.get("copyEnginePeakUtilPct").is_some() {
            let peak=finite(row.get("copyEnginePeakUtilPct"))
                .filter(|value|*value>=0.0&&*value<=100.0);
            entry["copyEnginePeakUtilPct"]=peak.map_or(Value::Null,|value|json!(value));
        }
        if row.get("copyEngineSamples").is_some() {
            entry["copyEngineSamples"]=safe_non_negative_integer(&row["copyEngineSamples"])
                .map_or(Value::Null,|value|json!(value));
        }
        if row.get("segmentCopies").is_some() {
            entry["segmentCopies"]=safe_non_negative_integer(&row["segmentCopies"])
                .map_or(Value::Null,|value|json!(value));
        }
        if let Some(fell)=row.get("freqFellDuringIdle").and_then(Value::as_bool) {
            entry["freqFellDuringIdle"]=json!(fell);
        }
        clean.push(entry);
    }
    Ok(Some(Value::Array(clean)))
}

/// The four derived readings the outcome and the finding taxonomy share, so
/// the two can never disagree about what the input measured.
fn classifier_sample_facts(input:&Value)->(f64,f64,f64,bool) {
    let count=numeric_or_zero(input.get("sampleCount")).max(0.0);
    let missing=numeric_or_zero(nullish(input,&["missingSampleCount","missingMetricsCount"])).max(0.0);
    let fresh=nullish(input,&["freshSampleCount"]).map(|v|numeric_or_zero(Some(v))).unwrap_or(count-missing);
    let fresh=if fresh.is_nan(){0.0}else{fresh.max(0.0)};
    let evidence=input.get("workloadEvidence")==Some(&Value::Bool(true))||workload_evidence_of(input);
    (count,missing,fresh,evidence)
}

pub fn classify_stability_run(input:&Value)->Value {
    let (count,missing,fresh,evidence)=classifier_sample_facts(input);
    let hint=input.get("outcomeHint").and_then(Value::as_str);
    let outcome=if input.get("cancelled")==Some(&Value::Bool(true))||hint==Some("cancelled"){"cancelled"}
        // A device-removed event inside the window is hardware evidence, not
        // missing data: it outranks an "unavailable" hint or a zero sample
        // count, so the report can never file a TDR under "device vanished".
        else if numeric_or_zero(input.get("tdrCount"))>0.0{"aborted"}
        else if input.get("aborted")==Some(&Value::Bool(true))||hint==Some("aborted"){"aborted"}
        else if input.get("unavailable")==Some(&Value::Bool(true))||hint==Some("unavailable")||count==0.0{"unavailable"}
        else if !evidence{"no-workload"}
        // A lane that ran but could not read is "not verified", never passed.
        // The ONE exception is an interface the driver does not implement:
        // that is a lane status ("unsupported"), not missing evidence.
        else if input.get("sysmanAvailable")==Some(&Value::Bool(false))
            &&input.get("sysmanUnsupported")!=Some(&Value::Bool(true)){"unavailable"}
        // A Sysman reset request, degraded memory or a Display driver fault
        // invalidates the run even when no TDR fired (the
        // black-screen-without-removal case).
        else if input.get("sysmanResetRequired")==Some(&Value::Bool(true))
            ||input.get("sysmanMemoryDegraded")==Some(&Value::Bool(true))
            ||input.get("driverFaultCount").is_some_and(|value|numeric_or_zero(Some(value))>0.0){"aborted"}
        // Per-segment verdicts are fail-closed: a failed segment aborts the
        // whole run, and any other non-pass (inconclusive, unknown, or a
        // row with no verdict at all) can never be reported as passed.
        else if segment_evidence_outcome(input.get("segmentEvidence"))==Some("aborted"){"aborted"}
        else if segment_evidence_outcome(input.get("segmentEvidence"))==Some("warning"){"warning"}
        // Zero artifact checks means the integrity probe never ran; that is
        // "not measured", never a pass.
        // A MISSING key is a legacy caller (absence = unknown, not zero); the
        // live runtime always sends the explicit counter.
        else if input.get("artifactChecks").is_some_and(|value|numeric_or_zero(Some(value))<=0.0){"warning"}
        else if fresh/count<0.8||missing>0.0||numeric_or_zero(input.get("driverErrorCount"))>0.0||numeric_or_zero(input.get("thresholdBreaches"))>0.0||numeric_or_zero(input.get("wheaErrorCount"))>0.0||input.get("allocationComplete")==Some(&Value::Bool(false)){"warning"}
        // A render fault the runner acknowledged is not a forced abort, but
        // the window is still a host measurement gap: never a pass.
        else if render_fault_count(input)>0.0{"warning"}
        else{"passed"};
    let mut seen=HashSet::new();let missing_metrics:Vec<String>=input["missingMetrics"].as_array().into_iter().flatten().map(js_string).filter(|s|seen.insert(s.clone())).take(32).collect();
    // Additive taxonomy: the legacy outcome above is untouched, and the class
    // is the maximum of the ordered findings (pass when there are none).
    let findings=dedupe_findings(&stability_findings(input));
    let verdict_class=findings.iter().map(|finding|finding.class).max().unwrap_or(StabilityClass::Pass);
    let verdict_reasons:Vec<Value>=findings.iter().map(|finding|finding.to_json()).collect();
    json!({"outcome":outcome,"workloadEvidence":evidence,"freshSampleCount":fresh,"sampleCount":count,"freshRatio":if count!=0.0{fresh/count}else{0.0},"missingMetrics":missing_metrics,
        "thresholdBreaches":numeric_or_zero(input.get("thresholdBreaches")).max(0.0),"driverErrorCount":numeric_or_zero(input.get("driverErrorCount")).max(0.0),"wheaErrorCount":numeric_or_zero(input.get("wheaErrorCount")).max(0.0),
        "verdictClass":verdict_class.as_str(),"verdictReasons":verdict_reasons})
}

/// The failure class of one native finding, ordered weakest to strongest so a
/// run verdict is the maximum of its findings. `Benign` and `Inconclusive` are
/// host measurement gaps; `Setting` and `Fatal` are real instability.
#[derive(Clone,Copy,Debug,PartialEq,Eq,PartialOrd,Ord)]
pub enum StabilityClass { Pass, Benign, Inconclusive, Setting, Fatal }

impl StabilityClass {
    pub fn as_str(self)->&'static str {
        match self { Self::Pass=>"pass",Self::Benign=>"benign",Self::Inconclusive=>"inconclusive",Self::Setting=>"setting",Self::Fatal=>"fatal" }
    }
    fn named(value:&str)->Option<Self> {
        match value { "pass"=>Some(Self::Pass),"benign"=>Some(Self::Benign),"inconclusive"=>Some(Self::Inconclusive),"setting"=>Some(Self::Setting),"fatal"=>Some(Self::Fatal),_=>None }
    }
}

/// One stable, host-independent reason. `code` is a fixed vocabulary token,
/// never host text; `class` says what it means for the tuning.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct StabilityFinding { pub code:&'static str, pub class:StabilityClass }

impl StabilityFinding {
    const fn new(code:&'static str,class:StabilityClass)->Self { Self{code,class} }
    fn to_json(self)->Value { json!({"code":self.code,"class":self.class.as_str()}) }
}

/// Every code the taxonomy emits, with its fixed class. Persistence
/// whitelists against this table, so a stored reason can never smuggle host
/// free text into a report.
const STABILITY_FINDING_CODES:&[(&str,StabilityClass)]=&[
    ("tdr",StabilityClass::Fatal),("whea",StabilityClass::Fatal),
    ("driver-fault",StabilityClass::Fatal),("sysman-reset",StabilityClass::Fatal),
    ("artifact",StabilityClass::Setting),("gpu-temperature",StabilityClass::Setting),
    ("threshold",StabilityClass::Setting),("workload-hung",StabilityClass::Setting),
    ("workload-stalled",StabilityClass::Setting),
    ("workload-error",StabilityClass::Inconclusive),("abort-unattributed",StabilityClass::Inconclusive),
    ("unavailable",StabilityClass::Inconclusive),("no-samples",StabilityClass::Inconclusive),
    ("no-workload",StabilityClass::Inconclusive),("artifact-checks-zero",StabilityClass::Inconclusive),
    ("fresh-ratio-low",StabilityClass::Inconclusive),("missing-metrics",StabilityClass::Inconclusive),
    ("allocation-incomplete",StabilityClass::Inconclusive),("segment-fail",StabilityClass::Inconclusive),
    ("segment-inconclusive",StabilityClass::Inconclusive),("segment-no-samples",StabilityClass::Inconclusive),
    ("segment-no-power",StabilityClass::Inconclusive),("segment-no-util",StabilityClass::Inconclusive),
    ("segment-idle-mid",StabilityClass::Inconclusive),
    ("segment-copy-evidence",StabilityClass::Benign),("driver-sampler-errors",StabilityClass::Benign),
    ("sysman-unreadable",StabilityClass::Benign),("segment-idle",StabilityClass::Benign),
    ("render-fault",StabilityClass::Inconclusive),
];
fn finding_class_for_code(code:&str)->Option<StabilityClass> {
    STABILITY_FINDING_CODES.iter().find(|(known,_)|*known==code).map(|(_,class)|*class)
}

/// The hard-gate vocabulary of `autonomous_segment_verdict`, mapped onto the
/// fixed finding classes. `None` means the gate is not a recognised hard gate.
fn gate_finding(gate:&str)->Option<StabilityFinding> {
    Some(match gate {
        "tdr"=>StabilityFinding::new("tdr",StabilityClass::Fatal),
        "artifact"=>StabilityFinding::new("artifact",StabilityClass::Setting),
        "whea"=>StabilityFinding::new("whea",StabilityClass::Fatal),
        "gpu-temperature"=>StabilityFinding::new("gpu-temperature",StabilityClass::Setting),
        "sysman-reset"=>StabilityFinding::new("sysman-reset",StabilityClass::Fatal),
        "workload-hung"=>StabilityFinding::new("workload-hung",StabilityClass::Setting),
        "workload-stalled"=>StabilityFinding::new("workload-stalled",StabilityClass::Setting),
        "workload-error"=>StabilityFinding::new("workload-error",StabilityClass::Inconclusive),
        "driver-fault"=>StabilityFinding::new("driver-fault",StabilityClass::Fatal),
        _=>return None,
    })
}

/// The existing abort-reason vocabulary (`segment_gate_for_abort`) mapped onto
/// the same gate names, so a named reason classifies exactly like its segment.
fn abort_reason_gate(reason:&str)->Option<&'static str> {
    Some(match reason {
        "tdr"=>"tdr","artifact-error"=>"artifact","whea"=>"whea","gpu-temperature"=>"gpu-temperature",
        "sysman-reset-required"|"sysman-memory-degraded"=>"sysman-reset",
        "workload-hung"=>"workload-hung","workload-stalled"=>"workload-stalled",
        "workload-error"=>"workload-error","driver-fault"=>"driver-fault",
        _=>return None,
    })
}

/// WebView2 process faults the host recorded while the run was active. The
/// runner's acknowledgement suppresses only the forced abort, never the
/// evidence: any fault is a host measurement gap that can never be a pass.
fn render_fault_count(input:&Value)->f64 {
    let count=numeric_or_zero(input.get("renderFaultCount"));
    if count>0.0 { return count; }
    input.get("renderFaults").and_then(Value::as_array).map_or(0.0,|rows|rows.len() as f64)
}

/// Whether the aborted run already carries a counter finding, so a nameless
/// abort is only called unattributed when there is truly nothing else.
fn abort_has_counter(input:&Value)->bool {
    numeric_or_zero(input.get("tdrCount"))>0.0
        || numeric_or_zero(input.get("wheaErrorCount"))>0.0
        || input.get("driverFaultCount").is_some_and(|value|numeric_or_zero(Some(value))>0.0)
        || input.get("sysmanResetRequired")==Some(&Value::Bool(true))
        || input.get("sysmanMemoryDegraded")==Some(&Value::Bool(true))
        || input.get("segmentEvidence").and_then(Value::as_array)
            .is_some_and(|rows|rows.iter().any(|row|row.get("verdict").and_then(Value::as_str)==Some("fail")))
}

fn segment_has_reading(row:&Value,keys:&[&str])->bool {
    keys.iter().any(|key|finite(row.get(*key)).is_some())
}

/// One recorded segment's finding, mirroring `autonomous_segment_verdict`:
/// a hard gate decides first, the copy engine is judged by its own
/// utilization, and idle/unknown or unmeasured segments are never a
/// fabricated pass. A stored non-pass always yields a reason, and a stored
/// pass is still cross-checked against its readings (fail-closed).
fn segment_finding(row:&Value,index:usize,total:usize)->Option<StabilityFinding> {
    let mode=row.get("mode").and_then(Value::as_str).unwrap_or("unknown");
    let verdict=row.get("verdict").and_then(Value::as_str).unwrap_or("inconclusive");
    if verdict=="fail" {
        return Some(row.get("failingGate").and_then(Value::as_str).and_then(gate_finding)
            .unwrap_or(StabilityFinding::new("segment-fail",StabilityClass::Setting)));
    }
    if mode=="copy-engine" {
        let judged=finite(row.get("copyEnginePeakUtilPct")).is_some_and(|peak|peak>=50.0)
            && finite(row.get("segmentCopies")).is_some_and(|copies|copies>0.0);
        return (!judged).then(||StabilityFinding::new("segment-copy-evidence",StabilityClass::Benign));
    }
    let edge=index==0||index+1>=total;
    if mode=="idle"||mode=="unknown" {
        return Some(if edge {StabilityFinding::new("segment-idle",StabilityClass::Benign)}
            else {StabilityFinding::new("segment-idle-mid",StabilityClass::Inconclusive)});
    }
    if row.get("samples").is_some_and(|value|numeric_or_zero(Some(value))<=0.0) {
        return Some(StabilityFinding::new("segment-no-samples",StabilityClass::Inconclusive));
    }
    if row.get("artifactChecks").is_some_and(|value|numeric_or_zero(Some(value))<=0.0) {
        return Some(StabilityFinding::new("artifact-checks-zero",StabilityClass::Inconclusive));
    }
    if !segment_has_reading(row,&["meanPowerW","maxPowerW"]) {
        return Some(StabilityFinding::new("segment-no-power",StabilityClass::Inconclusive));
    }
    if !segment_has_reading(row,&["meanUtilPct","maxUtilPct"]) {
        return Some(StabilityFinding::new("segment-no-util",StabilityClass::Inconclusive));
    }
    (verdict!="pass").then(||StabilityFinding::new("segment-inconclusive",StabilityClass::Inconclusive))
}

/// Ordered native findings for one classifier input, in the taxonomy's
/// precedence order: run-level evidence first, then segment evidence (fails
/// before other non-passes), then the soft counters. The class of the run is
/// their maximum, and `Pass` when the list is empty.
pub fn stability_findings(input:&Value)->Vec<StabilityFinding> {
    let (count,missing,fresh,evidence)=classifier_sample_facts(input);
    let hint=input.get("outcomeHint").and_then(Value::as_str);
    let aborted=input.get("aborted")==Some(&Value::Bool(true))||hint==Some("aborted");
    let mut findings=Vec::new();
    // A cancellation has no finding of its own: the user ended the run. Other
    // evidence recorded before that still classifies.
    if numeric_or_zero(input.get("tdrCount"))>0.0 {
        findings.push(StabilityFinding::new("tdr",StabilityClass::Fatal));
    }
    if aborted {
        let reason=input.get("abortReason").and_then(Value::as_str)
            .or_else(||input.get("reason").and_then(Value::as_str));
        match reason.and_then(abort_reason_gate).and_then(gate_finding) {
            Some(finding)=>findings.push(finding),
            None if !abort_has_counter(input)=>findings.push(StabilityFinding::new("abort-unattributed",StabilityClass::Inconclusive)),
            None=>{}
        }
    }
    // A render fault is host evidence whatever its abortReason says: an
    // acknowledged fault may let the run continue, but it can never pass.
    if render_fault_count(input)>0.0 {
        findings.push(StabilityFinding::new("render-fault",StabilityClass::Inconclusive));
    }
    if input.get("unavailable")==Some(&Value::Bool(true))||hint==Some("unavailable") {
        findings.push(StabilityFinding::new("unavailable",StabilityClass::Inconclusive));
    } else if count==0.0 {
        findings.push(StabilityFinding::new("no-samples",StabilityClass::Inconclusive));
    }
    if !evidence {
        findings.push(StabilityFinding::new("no-workload",StabilityClass::Inconclusive));
    }
    if input.get("sysmanAvailable")==Some(&Value::Bool(false))&&input.get("sysmanUnsupported")!=Some(&Value::Bool(true)) {
        findings.push(StabilityFinding::new("sysman-unreadable",StabilityClass::Benign));
    }
    if input.get("sysmanResetRequired")==Some(&Value::Bool(true))||input.get("sysmanMemoryDegraded")==Some(&Value::Bool(true)) {
        findings.push(StabilityFinding::new("sysman-reset",StabilityClass::Fatal));
    }
    if input.get("driverFaultCount").is_some_and(|value|numeric_or_zero(Some(value))>0.0) {
        findings.push(StabilityFinding::new("driver-fault",StabilityClass::Fatal));
    }
    if let Some(rows)=input.get("segmentEvidence").and_then(Value::as_array) {
        for (index,row) in rows.iter().enumerate() {
            if row.get("verdict").and_then(Value::as_str)==Some("fail") {
                if let Some(finding)=segment_finding(row,index,rows.len()) { findings.push(finding); }
            }
        }
        for (index,row) in rows.iter().enumerate() {
            if row.get("verdict").and_then(Value::as_str)!=Some("fail") {
                if let Some(finding)=segment_finding(row,index,rows.len()) { findings.push(finding); }
            }
        }
    }
    if input.get("artifactChecks").is_some_and(|value|numeric_or_zero(Some(value))<=0.0) {
        findings.push(StabilityFinding::new("artifact-checks-zero",StabilityClass::Inconclusive));
    }
    if fresh/count<0.8 {
        findings.push(StabilityFinding::new("fresh-ratio-low",StabilityClass::Inconclusive));
    }
    if missing>0.0 {
        findings.push(StabilityFinding::new("missing-metrics",StabilityClass::Inconclusive));
    }
    if numeric_or_zero(input.get("driverErrorCount"))>0.0 {
        findings.push(StabilityFinding::new("driver-sampler-errors",StabilityClass::Benign));
    }
    if numeric_or_zero(input.get("thresholdBreaches"))>0.0 {
        findings.push(StabilityFinding::new("threshold",StabilityClass::Setting));
    }
    if numeric_or_zero(input.get("wheaErrorCount"))>0.0 {
        findings.push(StabilityFinding::new("whea",StabilityClass::Fatal));
    }
    if input.get("allocationComplete")==Some(&Value::Bool(false)) {
        findings.push(StabilityFinding::new("allocation-incomplete",StabilityClass::Inconclusive));
    }
    findings
}

/// Dedupe by code (first occurrence wins), keep the precedence order and cap
/// the list at the eight reasons the wire contract carries.
fn dedupe_findings(findings:&[StabilityFinding])->Vec<StabilityFinding> {
    let mut seen=HashSet::new();
    findings.iter().copied().filter(|finding|seen.insert(finding.code)).take(8).collect()
}

/// The first segment that did not pass, in the shape later plumbing persists:
/// `{mode, verdict, failingGate, segmentIndex}`. A row without a recognised
/// verdict is a non-pass, never an assumed pass; `None` when every row passed
/// or no rows were recorded.
pub fn first_non_pass_segment(value:Option<&Value>)->Option<Value> {
    let rows=value?.as_array()?;
    rows.iter().enumerate().find_map(|(index,row)|{
        if row.get("verdict").and_then(Value::as_str)==Some("pass") { return None; }
        let verdict=match row.get("verdict").and_then(Value::as_str) {
            Some(verdict @ ("fail"|"inconclusive"))=>verdict,
            _=>"inconclusive",
        };
        let segment_index=finite(row.get("segmentIndex")).filter(|value|*value>=0.0&&value.fract()==0.0)
            .map(|value|value as u64).unwrap_or(index as u64);
        Some(json!({
            "mode":row.get("mode").and_then(Value::as_str).unwrap_or("unknown"),
            "verdict":verdict,
            "failingGate":row.get("failingGate").and_then(Value::as_str).map_or(Value::Null,|gate|json!(gate)),
            "segmentIndex":segment_index,
        }))
    })
}

/// Canonicalise the three policy values. Each entry is a whole number or
/// null (absent = the documented Windows default); anything else becomes null
/// rather than a guess.
fn clean_tdr_values(value:&Value)->Option<Value> {
    let object=value.as_object()?;
    let mut clean=Map::new();
    for key in ["level","delaySec","ddiDelaySec"] {
        let entry=object.get(key).and_then(Value::as_u64).map(|value|json!(value)).unwrap_or(Value::Null);
        clean.insert(key.into(),entry);
    }
    Some(Value::Object(clean))
}

/// The persisted `tdrPolicy` object. An unrecognised state drops the whole
/// object: a stored gate input must never be invented from a partial record.
fn clean_tdr_policy(value:&Value)->Result<Option<Value>,String> {
    let Some(object)=value.as_object() else { return Ok(None); };
    let Some(state)=object.get("state").and_then(Value::as_str)
        .filter(|state|["safe","unsafe","unknown"].contains(state)) else { return Ok(None); };
    let code=object.get("code").and_then(Value::as_str)
        .filter(|code|["tdr-policy-unsafe","tdr-reboot-pending","tdr-policy-unknown"].contains(code))
        .map(|code|json!(code)).unwrap_or(Value::Null);
    let reboot_pending=object.get("rebootPending").and_then(Value::as_bool).unwrap_or(false);
    let effective=object.get("effective").and_then(clean_tdr_values).unwrap_or(Value::Null);
    let observed=object.get("observed").and_then(clean_tdr_values).unwrap_or(Value::Null);
    let mut reasons=Vec::new();
    for reason in object.get("reasons").and_then(Value::as_array).into_iter().flatten() {
        let Some(reason)=reason.as_str() else { continue; };
        reasons.push(json!(slice(reason,120)?));
        if reasons.len()>=8 { break; }
    }
    let detail=object.get("detail").and_then(Value::as_str)
        .map(|detail|slice(detail,240)).transpose()?.unwrap_or_default();
    Ok(Some(json!({"state":state,"code":code,"rebootPending":reboot_pending,
        "effective":effective,"observed":observed,"reasons":reasons,"detail":detail})))
}

fn whea_stage(value: Option<&Value>) -> &str {
    match value.and_then(Value::as_str) {
        Some(s @ ("ok"|"display-baseline"|"whea-query"|"display-fault"|"identity"|"process"|"parse"|"unsupported"|"unchecked")) => s,
        _ => "unchecked",
    }
}
fn whea_reason(value: Option<&Value>) -> Value {
    match value.and_then(Value::as_str) {
        Some(s @ ("channel-unreadable"|"provider-missing"|"access-denied"|"command-failed"|"malformed-output"|"identity-unavailable"|"unsupported-host"|"unchecked")) => json!(s),
        _ => Value::Null,
    }
}
fn bounded_whea_text(value: Option<&Value>, max: usize) -> Value {
    let Some(text) = value.and_then(Value::as_str) else { return Value::Null; };
    let mut used = 0;
    let clean: String = text.chars().filter(|c| !c.is_control()).take_while(|c| {
        used += c.len_utf16(); used <= max
    }).collect();
    json!(clean)
}
fn normalize_whea(whea: &Value) -> Value {
    let n = |value: Option<&Value>| value.and_then(Value::as_u64).unwrap_or(0);
    let coverage = &whea["coverage"];
    json!({
        "available":whea.get("available").and_then(Value::as_bool).unwrap_or(false),
        "checked":whea.get("checked").and_then(Value::as_bool).unwrap_or(false),
        "stage":whea_stage(whea.get("stage")),
        "reasonCode":whea_reason(whea.get("reasonCode")),
        "error":bounded_whea_text(whea.get("error"),240),
        "records":n(whea.get("records")),
        "coverage":{"samples":n(coverage.get("samples")), "failures":n(coverage.get("failures")),
            "firstFailureAtUnix":coverage.get("firstFailureAtUnix").and_then(Value::as_u64),
            "lastFailureAtUnix":coverage.get("lastFailureAtUnix").and_then(Value::as_u64),
            "continuous":coverage.get("continuous").and_then(Value::as_bool).unwrap_or(false)}
    })
}
fn normalize_whea_warning(warning: &Value) -> Value {
    if !warning.is_object() { return Value::Null; }
    json!({"code":"whea-unreadable","stage":whea_stage(warning.get("stage")),
        "reasonCode":whea_reason(warning.get("reasonCode")),
        "message":bounded_whea_text(warning.get("message"),200).as_str().unwrap_or_default()})
}

pub fn normalize_stability_report(report:&Value,clock:&impl StabilityClock)->Result<Option<Value>,String> {
    if report.is_null(){return Err("Cannot read properties of null (reading 'target')".into());}
    let target=report.get("target").filter(|v|is_object(v)).unwrap_or(&Value::Null);
    let key=normalize_stable_device_key(target.get("deviceKey").filter(|v|!v.is_null()).or_else(||report.get("deviceKey")).unwrap_or(&Value::Null));
    let Some(key)=key else{return Ok(None);};
    let mut seen=HashSet::new();let mut missing=Vec::new();
    if let Some(metrics)=report["missingMetrics"].as_array(){
        // JS map() truncates every value before Set/slice, even after the
        // 32nd distinct metric. Refuse a split surrogate anywhere in input.
        for metric in metrics {let text=slice(&js_string(metric),80)?;if seen.insert(text.clone()){missing.push(text);}}
        missing.truncate(32);
    }
    let name=target.get("name").and_then(Value::as_str).map(|s|slice(s,160)).transpose()?;
    let id=finite(target.get("id")).filter(|v|v.fract()==0.0);
    let outcome=report.get("outcome").and_then(Value::as_str).filter(|s|["passed","warning","no-workload","unavailable","cancelled","aborted"].contains(s)).unwrap_or("unavailable");
    let run_id=report.get("runId").and_then(Value::as_str).filter(|s|s.encode_utf16().count()<=128).map(str::to_owned).unwrap_or_else(||format!("stability-{}",number_string(clock.now_ms())));
    let snapshot=report.get("settingsSnapshot").filter(|v|is_object(v)).map(spread).unwrap_or_default();
    let reason=report.get("reason").and_then(Value::as_str).map(|s|slice(s,240)).transpose()?;
    let mut normalized=json!({"runId":run_id,"target":{"deviceKey":key,"name":name,"id":id},"settingsSnapshot":snapshot,
        "sampleCount":js_round(numeric_or_zero(report.get("sampleCount"))).clamp(0.0,100000.0),"missingMetrics":missing,
        "workloadEvidence":report.get("workloadEvidence")==Some(&Value::Bool(true)),"outcome":outcome,
        "effectiveCadenceMs":clamp_cadence_ms(report.get("effectiveCadenceMs")).unwrap_or(STABILITY_CADENCE_MIN_MS),
        "effectiveDurationSec":clamp_duration_sec(report.get("effectiveDurationSec")).unwrap_or(STABILITY_DURATION_MIN_SEC),
        "startedAt":report.get("startedAt").filter(|v|v.is_string()).cloned().unwrap_or_else(||json!(clock.now_iso())),
        "endedAt":report.get("endedAt").filter(|v|v.is_string()).cloned().unwrap_or_else(||json!(clock.now_iso())),"reason":reason,
        "freshSampleCount":js_round(numeric_or_zero(report.get("freshSampleCount"))).max(0.0),
        "thresholdBreaches":js_round(numeric_or_zero(report.get("thresholdBreaches"))).max(0.0),
        "driverErrorCount":js_round(numeric_or_zero(report.get("driverErrorCount"))).max(0.0),
        "wheaErrorCount":js_round(numeric_or_zero(report.get("wheaErrorCount"))).max(0.0)});
    // New evidence is opt-in so reports written before this contract retain
    // their exact shape. Never persist unrecognised metrics or coverage keys.
    let count=|value:Option<&Value>| finite(value).map(|n|js_round(n).max(0.0) as u64).unwrap_or(0);
    if ["loadProfile","workloadProfile","workloadLevel","workloadLevelTicks",
        "workloadCycleMs","workloadPlanIntensity","curveCoverage","segmentEvidence","scheduleSeed"].iter().any(|key|report.get(*key).is_some()) {
        for key in ["loadProfile","workloadProfile"] {
            // A missing workloadProfile mirrors the loadProfile: every
            // producer that set only the request name meant the same run,
            // and the autonomous legacy rows pin exactly that shape.
            let value=if key=="workloadProfile" { report.get(key).or_else(||report.get("loadProfile")) } else { report.get(key) };
            normalized[key]=json!(profile_name(value));
        }
        let level=report.get("workloadLevel").and_then(Value::as_str)
            .filter(|level|["h","m","l"].contains(level));
        let ticks=report.get("workloadLevelTicks");
        normalized["workloadLevel"]=json!(level);
        normalized["workloadLevelTicks"]=json!({
            "h":count(ticks.and_then(|v|v.get("h"))),"m":count(ticks.and_then(|v|v.get("m"))),
            "l":count(ticks.and_then(|v|v.get("l")))
        });
        normalized["workloadCycleMs"]=json!(finite(report.get("workloadCycleMs")));
        normalized["workloadPlanIntensity"]=json!(finite(report.get("workloadPlanIntensity")));
    }
    // The schedule seed is echoed for an autonomous report (default 1 when
    // the row predates the field) or whenever a valid one was persisted.
    // A legacy report without either stays without the key, byte-identical.
    let report_seed=normalize_schedule_seed(report.get("scheduleSeed"));
    if report_seed.is_some() {
        normalized["scheduleSeed"]=json!(report_seed.unwrap());
    } else if normalized.get("loadProfile").and_then(Value::as_str)==Some("autonomous") {
        normalized["scheduleSeed"]=json!(1);
    }
    if let Some(evidence)=report.get("segmentEvidence") {
        if let Some(clean)=clean_segment_evidence(evidence)? {
            // Fail-closed at the persistence boundary too: a stored pass
            // whose segments say otherwise is downgraded, never preserved.
            if normalized.get("outcome").and_then(Value::as_str)==Some("passed") {
                match segment_evidence_outcome(Some(&clean)) {
                    Some(forced)=>{ normalized["outcome"]=json!(forced); }
                    None=>{}
                }
            }
            normalized["segmentEvidence"]=clean;
        }
    }
    if let Some(samples)=report.get("curveSamples").and_then(Value::as_array) {
        let clean: Vec<Value>=samples.iter().filter_map(|sample| {
            let seq=sample.get("s")?.as_u64()?;
            let level=sample.get("l")?.as_str().filter(|v|["h","m","l"].contains(v))?;
            let clock=sample.get("f")?.as_f64().filter(|v|v.is_finite())?;
            Some(json!({"s":seq,"l":level,"f":clock}))
        }).collect();
        normalized["curveSamples"]=json!(&clean[clean.len().saturating_sub(512)..]);
    }
    if let Some(coverage)=report.get("curveCoverage").filter(|value|value.is_object()) {
        let profile=profile_name(coverage.get("profile"));
        let samples=coverage.get("samples");
        let reason=coverage.get("reason").and_then(Value::as_str)
            .filter(|reason|["not-swept","no-samples","too-few-samples","levels-too-few","spread-too-small"].contains(reason));
        normalized["curveCoverage"]=json!({
            "profile":profile,
            "applicable":coverage.get("applicable").and_then(Value::as_bool).unwrap_or(false),
            "covered":profile=="curve-sweep" && coverage.get("covered")==Some(&Value::Bool(true)),
            "reason":reason,
            "clockLevels":count(coverage.get("clockLevels")).min(3),
            "clockSpreadMhz":finite(coverage.get("clockSpreadMhz")),
            "samples":{"h":count(samples.and_then(|s|s.get("h"))),"m":count(samples.and_then(|s|s.get("m"))),"l":count(samples.and_then(|s|s.get("l")))},
            "cycleMs":finite(coverage.get("cycleMs")),"intensity":finite(coverage.get("intensity"))
        });
    }
    if let Some(metrics)=report.get("metrics").and_then(Value::as_object) {
        let mut clean=Map::new();
        if metrics.contains_key("gpuVoltageV") {
            clean.insert("gpuVoltageV".into(),json!(finite(metrics.get("gpuVoltageV"))));
        }
        if let Some(throttle)=metrics.get("throttle") {
            clean.insert("throttle".into(),throttle.as_object().map(|_|throttle.clone()).unwrap_or(Value::Null));
        }
        if !clean.is_empty() { normalized["metrics"]=Value::Object(clean); }
    }
    if let Some(reason)=report.get("abortReason").and_then(Value::as_str) {
        normalized["abortReason"]=json!(slice(reason,80)?);
    }
    // Only the load-gate diagnostic has this contract; other abort kinds have
    // different shapes and must not be interpreted as a failed load floor.
    if let Some(details)=report.get("abortDetails").filter(|d|d.get("kind").and_then(Value::as_str)==Some("not-stressing")) {
        if let Some(floor)=details.get("failedFloor").and_then(Value::as_str).filter(|floor|
            ["checksPerSec","workloadUniqueBytesPerSec","workloadFramesInFlight","meanPowerW","gpuUtilPct"].contains(floor)) {
            let mut clean=Map::new();
            clean.insert("kind".into(),json!("not-stressing"));
            clean.insert("failedFloor".into(),json!(floor));
            for key in ["checks","checksPerSec","elapsedSec","windowSec","workloadUniqueBytesPerSec",
                "workloadPlanUniqueBytesPerSec","workloadFramesInFlight","meanPowerW","powerLimitW","meanUtilPct"] {
                if details.get(key).is_some() { clean.insert(key.into(),json!(finite(details.get(key)))); }
            }
            if let Some(required)=details.get("required").and_then(Value::as_object) {
                let mut values=Map::new();
                for key in ["checks","checksPerSec","workloadUniqueBytesRatioToPlan","workloadFramesInFlight","meanPowerFraction","meanUtilPct"] {
                    if required.contains_key(key) { values.insert(key.into(),json!(finite(required.get(key)))); }
                }
                clean.insert("required".into(),Value::Object(values));
            }
            normalized["abortDetails"]=Value::Object(clean);
        }
    }
    if let Some(bytes)=finite(report.get("vramTargetBytes")) { normalized["vramTargetBytes"]=json!(bytes.max(0.0)); }
    if let Some(bytes)=finite(report.get("vramAllocatedBytes")) { normalized["vramAllocatedBytes"]=json!(bytes.max(0.0)); }
    if let Some(complete)=report.get("vramAllocationComplete").and_then(Value::as_bool) {
        normalized["vramAllocationComplete"]=json!(complete);
    }
    // Diagnostics for a run that died with the host: how long cleanup took, how
    // many native writes hit a lost device, and the exit attribution if the
    // process was already unwinding. Absent when the runtime did not record one.
    if let Some(value)=finite(report.get("finishCleanupMs")).filter(|value|*value>=0.0) {
        normalized["finishCleanupMs"]=json!(js_round(value));
    }
    if let Some(value)=finite(report.get("deviceLostDuringApply")).filter(|value|*value>=0.0) {
        normalized["deviceLostDuringApply"]=json!(js_round(value));
    }
    if let Some(reason)=report.get("exitReason").and_then(Value::as_str).filter(|reason|!reason.is_empty()) {
        normalized["exitReason"]=json!(slice(reason,80)?);
    }
    if let Some(rows)=report.get("thresholds").and_then(Value::as_array) {
        let mut seen=HashSet::new();
        let mut thresholds=Vec::new();
        for row in rows {
            let Some(metric)=row.get("metric").and_then(Value::as_str).filter(|metric| !metric.is_empty()) else { continue; };
            let Some(value)=finite(row.get("value")) else { continue; };
            let Some(limit)=finite(row.get("limit")) else { continue; };
            let metric=slice(metric,32)?;
            if value<=limit || !seen.insert(metric.clone()) { continue; }
            let mut observation=json!({"metric":metric,"value":value,"limit":limit});
            // Keep the comparison unit explicit on the evidence: a watts-vs-
            // percent regression must be visible on the breach itself.
            if let Some(unit)=row.get("unit").and_then(Value::as_str).filter(|unit|!unit.is_empty()) {
                let unit=slice(unit,16)?;
                observation["unit"]=json!(unit.clone());
                observation["limitUnit"]=json!(unit.clone());
                observation["measuredUnit"]=json!(unit);
            }
            thresholds.push(observation);
            if thresholds.len()>=16 { break; }
        }
        if !thresholds.is_empty() { normalized["thresholds"]=Value::Array(thresholds); }
    }
    if let Some(limits)=report.get("thresholdLimits").filter(|value|is_object(value)) {
        let mut clean=serde_json::Map::new();
        for key in ["powerW","currentTempC"] {
            if let Some(value)=finite(limits.get(key)).filter(|value|*value>0.0) {
                clean.insert(key.into(),json!(value));
            }
        }
        if !clean.is_empty() { normalized["thresholdLimits"]=Value::Object(clean); }
    }
    if let Some(sources)=report.get("thresholdSources").filter(|value|is_object(value)) {
        let mut clean=serde_json::Map::new();
        for key in ["powerW","currentTempC"] {
            if let Some(source)=sources.get(key).and_then(Value::as_str).filter(|source|!source.is_empty()) {
                clean.insert(key.into(),json!(slice(source,80)?));
            }
        }
        if !clean.is_empty() { normalized["thresholdSources"]=Value::Object(clean); }
    }
    if let Some(fallback)=report.get("thresholdFallback").and_then(Value::as_bool) {
        normalized["thresholdFallback"]=json!(fallback);
    }
    if let Some(fallbacks)=report.get("thresholdFallbacks").and_then(Value::as_array) {
        let cleaned: Vec<Value>=fallbacks.iter().filter_map(Value::as_str)
            .filter(|metric|["powerW","currentTempC"].contains(metric))
            .map(|metric|json!(metric)).collect();
        normalized["thresholdFallbacks"]=json!(cleaned);
    }
    // Units and the power-gate decision are first-class evidence: a skipped
    // power gate (no watt threshold derivable) must stay visible in the
    // persisted report instead of silently reading as a clean zero.
    if let Some(units)=report.get("thresholdUnits").filter(|value|value.is_object()) {
        let mut clean=Map::new();
        for key in ["powerLimit","powerThreshold","powerMeasurement","temperatureLimit","temperatureMeasurement"] {
            if let Some(unit)=units.get(key).and_then(Value::as_str).filter(|unit|!unit.is_empty()) {
                clean.insert(key.into(),json!(slice(unit,16)?));
            }
        }
        if !clean.is_empty() { normalized["thresholdUnits"]=Value::Object(clean); }
    }
    if let Some(power)=report.get("powerThreshold").filter(|value|value.is_object()) {
        let mut clean=Map::new();
        if let Some(gate)=power.get("gate").and_then(Value::as_str)
            .filter(|gate|["active","skipped","fallback"].contains(gate)) {
            clean.insert("gate".into(),json!(gate));
        }
        for key in ["unit","measurementUnit","derivedFrom","rawUnit","source","reason"] {
            if let Some(text)=power.get(key).and_then(Value::as_str).filter(|text|!text.is_empty()) {
                clean.insert(key.into(),json!(slice(text,160)?));
            }
        }
        if let Some(value)=power.get("derived").and_then(Value::as_bool) {
            clean.insert("derived".into(),json!(value));
        }
        if let Some(value)=power.get("percentScale").and_then(Value::as_bool) {
            clean.insert("percentScale".into(),json!(value));
        }
        if let Some(value)=finite(power.get("rawValue")) {
            clean.insert("rawValue".into(),json!(value));
        }
        if let Some(value)=finite(power.get("boardPowerDefaultW")).filter(|value|*value>0.0) {
            clean.insert("boardPowerDefaultW".into(),json!(value));
        }
        if !clean.is_empty() { normalized["powerThreshold"]=Value::Object(clean); }
    }
    // Per-metric aggregates: what the card actually did during the run, so a
    // finished report can be reviewed offline instead of from a screenshot.
    // VRAM temperature is aggregated like the core temperature; an aggregate
    // with no samples is omitted (never zero-filled), exactly like the others.
    if let Some(stats)=report.get("metricStats").and_then(Value::as_object) {
        let mut clean=serde_json::Map::new();
        for key in ["powerW","currentTempC","coreClockMhz","vramClockMhz","gpuUtilPct","vramTempC"] {
            let Some(row)=stats.get(key).and_then(Value::as_object) else { continue; };
            let count=finite(row.get("count")).unwrap_or(0.0);
            if count<1.0 { continue; }
            let (Some(min),Some(mean),Some(max))=(finite(row.get("min")),finite(row.get("mean")),finite(row.get("max"))) else { continue; };
            clean.insert(key.into(),json!({"count":js_round(count),"min":min,"mean":mean,"max":max}));
        }
        if !clean.is_empty() { normalized["metricStats"]=Value::Object(clean); }
    }
    // Engine and node peaks are reported exactly as measured: a peak is the
    // evidence that the card was loaded, so it is never clamped or smoothed.
    if let Some(peaks)=report.get("enginePeaks").and_then(Value::as_object) {
        let mut clean=serde_json::Map::new();
        for (name,value) in peaks {
            let Some(value)=finite(Some(value)) else { continue; };
            clean.insert(slice(name,24)?,json!(value));
            if clean.len()>=8 { break; }
        }
        if !clean.is_empty() { normalized["enginePeaks"]=Value::Object(clean); }
    }
    if let Some(peaks)=report.get("nodePeaks").and_then(Value::as_object) {
        let mut clean=serde_json::Map::new();
        for (node,value) in peaks {
            let Ok(node)=node.parse::<u32>() else { continue; };
            let Some(value)=finite(Some(value)) else { continue; };
            clean.insert(node.to_string(),json!(value));
            if clean.len()>=16 { break; }
        }
        if !clean.is_empty() { normalized["nodePeaks"]=Value::Object(clean); }
    }
    // Per-sample utilization diagnostics: one float per sample (null where the
    // reading was missing) and, per sample, the wall interval and per-node tick
    // deltas behind it. Bounded so a report stays a few KB.
    if let Some(series)=report.get("utilSeries").and_then(Value::as_array) {
        let cleaned:Vec<Value>=series.iter().take(600)
            .map(|value|finite(Some(value)).map_or(Value::Null,|value|json!(value))).collect();
        if !cleaned.is_empty() { normalized["utilSeries"]=json!(cleaned); }
    }
    if let Some(samples)=report.get("utilSamples").and_then(Value::as_array) {
        let mut cleaned=Vec::new();
        for sample in samples.iter().take(600) {
            let Some(object)=sample.as_object() else { continue; };
            let nodes:Option<Vec<Value>>=object.get("nodes").and_then(Value::as_array).map(|rows|rows.iter()
                .filter_map(|row|{
                    let row=row.as_array()?;
                    Some(json!([finite(row.first())?,finite(row.get(1))?,finite(row.get(2))?]))
                }).take(64).collect());
            cleaned.push(json!({
                "atMs":finite(object.get("atMs")),
                "wallMs":finite(object.get("wallMs")),
                "nodes":nodes,
            }));
        }
        if !cleaned.is_empty() { normalized["utilSamples"]=json!(cleaned); }
    }
    for key in ["workloadSubmits","workloadDraws","workloadCopies","workloadErrors",
        "workloadFramesInFlight","workloadSweepPasses","workloadBandwidthBytesPerSec",
        "workloadUniqueBytes","workloadUniqueBytesPerSec","workloadPeakBytesPerSec"] {
        if let Some(value)=finite(report.get(key)).filter(|value|*value>=0.0) {
            normalized[key]=json!(js_round(value));
        }
    }
    // The submit thread's own explanation of why it stopped. Without it a
    // persisted report carried `workloadErrors: 1` and no cause, which is
    // exactly the gap that made an aborted UV baseline unreadable offline.
    if let Some(text)=report.get("workloadError").and_then(Value::as_str) {
        if let Some(text)=clean_workload_error(text) { normalized["workloadError"]=json!(text); }
    }
    // Bandwidth provenance: the legacy counter is issued traffic, never DRAM
    // throughput, and a report must carry that basis. The unique figure is the
    // DRAM-comparable one; its flag survives so a reader of a reloaded report
    // can still see that the number was implausible for this card.
    if let Some(basis)=report.get("workloadBandwidthBasis").and_then(Value::as_str)
        .filter(|basis|["issued"].contains(basis)) {
        normalized["workloadBandwidthBasis"]=json!(basis);
    }
    if let Some(basis)=report.get("workloadUniqueBytesBasis").and_then(Value::as_str)
        .filter(|basis|["unique"].contains(basis)) {
        normalized["workloadUniqueBytesBasis"]=json!(basis);
    }
    if let Some(flag)=report.get("workloadUniqueBytesExceedsPeak").and_then(Value::as_bool) {
        normalized["workloadUniqueBytesExceedsPeak"]=json!(flag);
    }
    // VRAM-temperature provenance: a value without its source is exactly the
    // silent-null failure this report exists to prevent.
    if let Some(source)=report.get("vramTempSource").and_then(Value::as_str)
        .filter(|source|["igcl","lhm"].contains(source)) {
        normalized["vramTempSource"]=json!(source);
    }
    // The run's VRAM temperature, flat next to that source. `metricStats` keeps
    // the aggregate (count/min/mean/max); this is the last measured value, and a
    // null (never sampled) is omitted rather than written as zero.
    if let Some(value)=finite(report.get("vramTempC")) {
        normalized["vramTempC"]=json!(value);
    }
    // Device-removed, render-integrity and probe-readback counters are workload
    // health evidence. Present only when the producer reported one, so reports
    // written before the stress checks existed keep their exact shape.
    for key in ["tdrCount","artifactErrorCount","artifactChecks"] {
        if let Some(value)=finite(report.get(key)).filter(|value|*value>=0.0) {
            normalized[key]=json!(js_round(value));
        }
    }
    if let Some(finished)=report.get("workloadThreadFinished").and_then(Value::as_bool) {
        normalized["workloadThreadFinished"]=json!(finished);
    }
    // Probe-window evidence: a run that ended (or aborted) inside a blocking
    // readback keeps that fact and its wait. Both are additive; a report
    // written before the field existed keeps its exact shape.
    if let Some(probing)=report.get("workloadProbeInFlight").and_then(Value::as_bool) {
        normalized["workloadProbeInFlight"]=json!(probing);
    }
    if let Some(wait)=finite(report.get("workloadProbeWaitMs")).filter(|value|*value>=0.0) {
        normalized["workloadProbeWaitMs"]=json!(js_round(wait));
    }
    // Cadence and its worst observed wait, additive next to the window above.
    // A report written before these existed keeps its exact shape (no key).
    if let Some(interval)=finite(report.get("workloadProbeInterval")).filter(|value|*value>=0.0&&*value<=64.0) {
        normalized["workloadProbeInterval"]=json!(js_round(interval));
    }
    if let Some(wait)=finite(report.get("workloadProbeWaitMsMax")).filter(|value|*value>=0.0) {
        normalized["workloadProbeWaitMsMax"]=json!(js_round(wait));
    }
    // The run WHEA delta is the verdict basis; the lifetime total stays in
    // `wheaErrorCount`. Present only when the producer measured one.
    if let Some(value)=finite(report.get("wheaDelta")).filter(|value|*value>=0.0) {
        normalized["wheaDelta"]=json!(js_round(value));
    }
    if let Some(whea)=report.get("whea").filter(|value|value.is_object()) {
        let clean=normalize_whea(whea);
        normalized["wheaAvailable"]=clean["available"].clone();
        normalized["wheaRecords"]=clean["records"].clone();
        normalized["whea"]=clean;
        if let Some(warning)=report.get("wheaWarning") {
            normalized["wheaWarning"]=normalize_whea_warning(warning);
        }
    }
    if report.get("whea").is_none() {
        if let Some(value)=report.get("wheaAvailable").and_then(Value::as_bool) {
            normalized["wheaAvailable"]=json!(value);
        }
    }
    // wheaRecords was an array; it is now a count. Convert legacy arrays on read.
    if let Some(value)=report.get("wheaRecords") {
        let count = if let Some(rows)=value.as_array() {
            Some(rows.len() as u64)
        } else {
            value.as_u64().or_else(|| value.as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0 && n.fract() == 0.0 && *n < u64::MAX as f64)
                .map(|n| n as u64))
        };
        if let Some(count)=count {
            normalized["wheaRecords"]=json!(count);
        } else if let Some(object)=normalized.as_object_mut() {
            object.remove("wheaRecords");
        }
    }
    // Driver-fault evidence: the Display record ids, their time and the raw
    // message, capped like the other evidence arrays.
    if let Some(value)=finite(report.get("driverFaultCount")).filter(|value|*value>=0.0) {
        normalized["driverFaultCount"]=json!(js_round(value));
    }
    if let Some(rows)=report.get("driverFaults").and_then(Value::as_array) {
        let mut clean=Vec::new();
        for row in rows.iter().take(8) {
            let Some(id)=finite(row.get("id")) else { continue; };
            clean.push(json!({
                "id":js_round(id),
                "recordId":js_round(finite(row.get("recordId")).unwrap_or(0.0)),
                "time":row.get("time").and_then(Value::as_str).map(|text|slice(text,40)).transpose()?.unwrap_or_default(),
                "message":row.get("message").and_then(Value::as_str).map(|text|slice(text,240)).transpose()?.unwrap_or_default(),
            }));
        }
        if !clean.is_empty() { normalized["driverFaults"]=Value::Array(clean); }
    }
    // WebView2 process-failure evidence: kind + timestamp + the run id that
    // was active when the event landed. Bounded like the other evidence rows.
    if let Some(rows)=report.get("renderFaults").and_then(Value::as_array) {
        let mut clean=Vec::new();
        for row in rows.iter().take(8) {
            let Some(kind)=row.get("kind").and_then(Value::as_str).filter(|kind|!kind.is_empty()) else { continue; };
            let Some(at)=finite(row.get("at")).filter(|value|*value>=0.0) else { continue; };
            clean.push(json!({
                "kind":slice(kind,64)?,
                "at":js_round(at),
                "runId":row.get("runId").and_then(Value::as_str).map(|id|slice(id,128)).transpose()?.unwrap_or_default(),
            }));
        }
        if !clean.is_empty() { normalized["renderFaults"]=Value::Array(clean); }
    }
    // Effective probe coverage. `checks` is completed readbacks, not a claim
    // that the user's screen was clean; the copy says so explicitly.
    if let Some(coverage)=report.get("probeCoverage").filter(|value|is_object(value)) {
        let mut clean=serde_json::Map::new();
        if let Some(value)=finite(coverage.get("checks")).filter(|value|*value>=0.0) { clean.insert("checks".into(),json!(js_round(value))); }
        if let Some(value)=finite(coverage.get("checksPerSec")).filter(|value|*value>=0.0) { clean.insert("checksPerSec".into(),json!(value)); }
        if let Some(value)=finite(coverage.get("checksPerSecRaw")).filter(|value|*value>=0.0) { clean.insert("checksPerSecRaw".into(),json!(value)); }
        if let Some(value)=finite(coverage.get("elapsedSecRaw")).filter(|value|*value>=0.0) { clean.insert("elapsedSecRaw".into(),json!(value)); }
        if let Some(value)=finite(coverage.get("windowSec")).filter(|value|*value>=0.0) { clean.insert("windowSec".into(),json!(js_round(value))); }
        // ELAPSED window: the checks are measured against this, not against the
        // declared duration, so an aborted run keeps a meaningful rate.
        if let Some(value)=finite(coverage.get("elapsedSec")).filter(|value|*value>=0.0) {
            clean.insert("elapsedSec".into(),json!((value*10.0).round()/10.0));
        }
        // Probe residency: the mode enum is clamped to the vocabulary the
        // workload publishes, and the three counts are bounded sanity values.
        // They are what proves the probe reached DRAM rather than L2.
        if let Some(mode)=coverage.get("mode").and_then(Value::as_str)
            .filter(|mode|["lagged-dram"].contains(mode)) {
            clean.insert("mode".into(),json!(mode));
        }
        // Compute-side coverage, additive next to the memory residency: the
        // mode enum is the workload's chosen vocabulary, and `aluBands` is the
        // exact-ALU band count inside the same readback.
        if let Some(mode)=coverage.get("computeOracle").and_then(Value::as_str)
            .filter(|mode|["exact-alu","not-measured"].contains(mode)) {
            clean.insert("computeOracle".into(),json!(mode));
        }
        for (key,bound) in [("lagSubmissions",64.0),("bandsPerCheck",16.0),("verificationTargets",8.0),("aluBands",8.0),
            ("cycleSubmissions",4096.0),("cycleChecks",4096.0)] {
            if let Some(value)=finite(coverage.get(key)).filter(|value|*value>=0.0&&*value<=bound) {
                clean.insert(key.into(),json!(js_round(value)));
            }
        }
        // Probe cadence and its worst observed wait, additive next to the
        // residency fields: without them a stored run cannot show that the
        // probe was asking every submission and waiting seconds on each one.
        // `probeInterval` is bounded to the workload clamp; 0 (no cadence
        // published) is allowed too, so a legacy seam normalizes unchanged.
        if let Some(value)=finite(coverage.get("probeInterval")).filter(|value|*value>=0.0&&*value<=64.0) {
            clean.insert("probeInterval".into(),json!(js_round(value)));
        }
        if let Some(value)=finite(coverage.get("probeWaitMsMax")).filter(|value|*value>=0.0) {
            clean.insert("probeWaitMsMax".into(),json!(js_round(value)));
        }
        if !clean.is_empty() { normalized["probeCoverage"]=Value::Object(clean); }
    }
    // First render-integrity failure attribution: which half of the probe
    // failed and where. Additive - a clean run writes no key, and a report from
    // before the field keeps its exact shape.
    if let Some(failure)=report.get("workloadArtifactFailure").filter(|value|value.is_object()) {
        let mut clean=serde_json::Map::new();
        for key in ["bandProbeFailed","aluOracleFailed"] {
            if let Some(value)=failure.get(key).and_then(Value::as_bool) { clean.insert(key.into(),json!(value)); }
        }
        for key in ["bandProbeMismatchedBytes","aluOracleMismatchedBytes"] {
            if let Some(value)=finite(failure.get(key)).filter(|value|*value>=0.0) { clean.insert(key.into(),json!(js_round(value))); }
        }
        for (key,bound) in [("target",4096.0),("bandStart",4096.0),("bandTick",1e15),("tick",1e15),("seed",4_294_967_296.0)] {
            if let Some(value)=finite(failure.get(key)).filter(|value|*value>=0.0&&*value<=bound) {
                clean.insert(key.into(),json!(js_round(value)));
            }
        }
        if !clean.is_empty() { normalized["workloadArtifactFailure"]=Value::Object(clean); }
    }
    // Sysman health: read-only evidence, bounded to the fields the verdict and
    // the UI use.
    if let Some(sysman)=report.get("sysman").filter(|value|is_object(value)) {
        let mut clean=serde_json::Map::new();
        for key in ["available","checked","repaired","requiresReset","memoryDegraded"] {
            if let Some(value)=sysman.get(key).and_then(Value::as_bool) { clean.insert(key.into(),json!(value)); }
        }
        if let Some(value)=finite(sysman.get("reset")).filter(|value|*value>=0.0) { clean.insert("reset".into(),json!(js_round(value))); }
        if let Some(text)=sysman.get("bdf").and_then(Value::as_str) { clean.insert("bdf".into(),json!(slice(text,32)?)); }
        for key in ["status","memoryStatus"] {
            if let Some(text)=sysman.get(key).and_then(Value::as_str).filter(|text|!text.is_empty()) {
                clean.insert(key.into(),json!(slice(text,16)?));
            }
        }
        for key in ["error","memoryError"] {
            if let Some(text)=sysman.get(key).and_then(Value::as_str).filter(|text|!text.is_empty()) {
                clean.insert(key.into(),json!(slice(text,240)?));
            }
        }
        if let Some(memory)=sysman.get("memory").filter(|value|is_object(value)) {
            let mut clean_memory=serde_json::Map::new();
            if let Some(value)=finite(memory.get("health")).filter(|value|*value>=0.0) { clean_memory.insert("health".into(),json!(js_round(value))); }
            if let Some(text)=memory.get("label").and_then(Value::as_str) { clean_memory.insert("label".into(),json!(slice(text,16)?)); }
            if !clean_memory.is_empty() { clean.insert("memory".into(),Value::Object(clean_memory)); }
        }
        if !clean.is_empty() { normalized["sysman"]=Value::Object(clean); }
    }
    // The TDR verdict is additive gate evidence: an offline report keeps it so
    // the renderer gate that runs later sees the same policy the run started
    // under. The flat mirrors travel with it (they are what the UI reads).
    if let Some(policy)=report.get("tdrPolicy") {
        if let Some(policy)=clean_tdr_policy(policy)? { normalized["tdrPolicy"]=policy; }
    }
    if let Some(state)=report.get("tdrPolicyState").and_then(Value::as_str)
        .filter(|state|["safe","unsafe","unknown"].contains(state)) {
        normalized["tdrPolicyState"]=json!(state);
    }
    if let Some(code)=report.get("tdrPolicyCode").and_then(Value::as_str)
        .filter(|code|["tdr-policy-unsafe","tdr-reboot-pending","tdr-policy-unknown"].contains(code)) {
        normalized["tdrPolicyCode"]=json!(code);
    }
    if let Some(pending)=report.get("tdrRebootPending").and_then(Value::as_bool) {
        normalized["tdrRebootPending"]=json!(pending);
    }
    if let Some(warning)=report.get("tdrPolicyWarning") {
        normalized["tdrPolicyWarning"]=match warning.as_str() {
            Some(text)=>json!(slice(text,240)?),
            None=>Value::Null,
        };
    }
    // The normalized request is echoed on the start reply. Absent in older
    // reports, so their exact shape is preserved.
    if let Some(on_abort)=report.get("onAbort").and_then(Value::as_str)
        .filter(|target|["none","restore-lkg","reset-default"].contains(target)) {
        normalized["onAbort"]=json!(on_abort);
    }
    if let Some(validation)=report.get("validation").and_then(Value::as_bool) {
        normalized["validation"]=json!(validation);
    }
    // Revert-on-abort evidence. The four fields travel together whenever the
    // run recorded a revert decision; an older report that predates the field
    // set keeps its exact shape. Enums are clamped to the documented
    // vocabulary and the error is bounded like every other diagnostic string.
    if report.get("revertState").is_some() {
        let revert_state=report.get("revertState").and_then(Value::as_str)
            .filter(|state|["none","pending","reverted","failed","unavailable"].contains(state))
            .unwrap_or("none");
        let revert_target=report.get("revertTarget").and_then(Value::as_str)
            .filter(|target|["stock","lkg"].contains(target));
        let reverted=report.get("reverted").and_then(Value::as_bool);
        let revert_error=report.get("revertError").and_then(Value::as_str)
            .filter(|error|!error.is_empty()).map(|error|slice(error,240)).transpose()?;
        normalized["revertState"]=json!(revert_state);
        normalized["revertTarget"]=revert_target.map_or(Value::Null,|target|json!(target));
        normalized["reverted"]=reverted.map_or(Value::Null,|value|json!(value));
        normalized["revertError"]=revert_error.map_or(Value::Null,|error|json!(error));
    }
    // Session last-known-good bookkeeping. Only a validation pass can carry
    // it, and only when the tuple could NOT be remembered - absence means
    // "not applicable yet", so a pre-B3 report keeps its exact shape.
    if let Some(error)=report.get("lkgError").and_then(Value::as_str).filter(|error|!error.is_empty()) {
        normalized["lkgError"]=json!(slice(error,240)?);
    }
    // Verdict taxonomy: additive and opt-in. A report written before the
    // taxonomy existed carries none of these keys and normalizes exactly as
    // it did. Reason codes are whitelisted to the fixed vocabulary (never
    // host text), their class is derived from the code, duplicates are
    // dropped and the list is capped like the classifier output. The stored
    // class is raised to the maximum reason class, so a persisted pass can
    // never hide a fatal reason.
    if report.get("verdictClass").is_some() || report.get("verdictReasons").is_some() {
        let mut reasons=Vec::new();
        let mut seen=HashSet::new();
        for row in report.get("verdictReasons").and_then(Value::as_array).into_iter().flatten() {
            let Some(code)=row.get("code").and_then(Value::as_str) else { continue; };
            let Some(class)=finding_class_for_code(code) else { continue; };
            if !seen.insert(code.to_owned()) { continue; }
            reasons.push(json!({"code":code,"class":class.as_str()}));
            if reasons.len()>=8 { break; }
        }
        let measured=reasons.iter().filter_map(|row|row.get("class").and_then(Value::as_str))
            .filter_map(StabilityClass::named).max();
        let stored=report.get("verdictClass").and_then(Value::as_str).and_then(StabilityClass::named);
        let class=match (stored,measured) {
            (Some(stored),Some(measured))=>stored.max(measured),
            (Some(stored),None)=>stored,
            (None,Some(measured))=>measured,
            (None,None)=>StabilityClass::Inconclusive,
        };
        normalized["verdictClass"]=json!(class.as_str());
        normalized["verdictReasons"]=Value::Array(reasons);
    }
    if let Some(summary)=report.get("segmentSummary").filter(|value|value.is_object()) {
        let mode=summary.get("mode").and_then(Value::as_str).map(|mode|slice(mode,64)).transpose()?;
        let verdict=summary.get("verdict").and_then(Value::as_str)
            .filter(|verdict|["pass","fail","inconclusive"].contains(verdict)).unwrap_or("inconclusive");
        let failing_gate=summary.get("failingGate").and_then(Value::as_str).map(|gate|slice(gate,80)).transpose()?;
        let segment_index=finite(summary.get("segmentIndex")).filter(|value|*value>=0.0&&value.fract()==0.0)
            .map(|value|value as u64);
        normalized["segmentSummary"]=json!({"mode":mode,"verdict":verdict,"failingGate":failing_gate,"segmentIndex":segment_index});
    }
    Ok(Some(normalized))
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Clock {ms:f64,iso:String}
    impl StabilityClock for Clock{fn now_ms(&self)->f64{self.ms}fn now_iso(&self)->&str{&self.iso}}
    fn semantic_numbers(value:Value)->Value {match value{Value::Number(n)=>json!(n.as_f64().unwrap()),Value::Array(a)=>Value::Array(a.into_iter().map(semantic_numbers).collect()),Value::Object(o)=>Value::Object(o.into_iter().map(|(k,v)|(k,semantic_numbers(v))).collect()),other=>other}}

    #[test]
    fn curve_samples_whitelist_round_trip() {
        let clock=Clock{ms:0.0,iso:"fixed".into()};
        let mut samples: Vec<Value>=(0..520).map(|s|json!({"s":s,"l":"h","f":1000.0,"extra":"denied"})).collect();
        samples.push(json!({"s":-1,"l":"h","f":1}));
        samples.push(json!({"s":1,"l":"H","f":1}));
        samples.push(json!({"s":1,"l":"l","f":"bad"}));
        let report=normalize_stability_report(&json!({"deviceKey":"gpu-a","curveSamples":samples}),&clock).unwrap().unwrap();
        let actual=report["curveSamples"].as_array().unwrap();
        assert_eq!(actual.len(),512);
        assert!(actual.iter().all(|v|v.as_object().unwrap().len()==3));
        assert_eq!(normalize_stability_report(&report,&clock).unwrap().unwrap()["curveSamples"],report["curveSamples"]);
    }

    #[test]
    fn load_profile_request_and_report_contract() {
        let mut request=json!({"deviceKey":"gpu-a","cadenceMs":500,"durationSec":30});
        assert_eq!(normalize_stability_request(&request).unwrap()["loadProfile"],"soak");
        for profile in ["soak","curve-sweep"] {
            request["loadProfile"]=json!(profile);
            assert_eq!(normalize_stability_request(&request).unwrap()["loadProfile"],profile);
        }
        for value in [json!(null),json!("Soak"),json!("curve_sweep"),json!(""),json!(42),json!({})] {
            request["loadProfile"]=value;
            assert_eq!(normalize_stability_request(&request).unwrap_err(),"stability load profile is invalid");
        }
        let clock=Clock{ms:1000.0,iso:"fixed".into()};
        let coverage=json!({"profile":"curve-sweep","applicable":true,"covered":true,"reason":null,
            "clockLevels":3,"clockSpreadMhz":120.0,"samples":{"h":2,"m":3,"l":4},"cycleMs":1000.0,"intensity":0.7});
        let input=json!({"deviceKey":"gpu-a","loadProfile":"curve-sweep","curveCoverage":coverage,
            "metrics":{"gpuVoltageV":0.95,"secret":"discard"}});
        let report=normalize_stability_report(&input,&clock).unwrap().unwrap();
        assert_eq!(report["loadProfile"],"curve-sweep");
        assert_eq!(report["curveCoverage"],coverage);
        let mut shortfall=input.clone();
        shortfall["curveCoverage"]["covered"]=json!(false);
        shortfall["curveCoverage"]["reason"]=json!("too-few-samples");
        let report=normalize_stability_report(&shortfall,&clock).unwrap().unwrap();
        assert_eq!(report["curveCoverage"],shortfall["curveCoverage"]);
        assert_eq!(report["metrics"],json!({"gpuVoltageV":0.95}));
        let invalid=json!({"deviceKey":"gpu-a","loadProfile":"bad","curveCoverage":{
            "profile":"bad","covered":true,"applicable":"yes","clockLevels":9,"clockSpreadMhz":"bad",
            "samples":{"h":-1,"m":2.6,"l":"4"},"reason":"bad","cycleMs":null,"intensity":false},
            "metrics":{"gpuVoltageV":"bad"}});
        let report=normalize_stability_report(&invalid,&clock).unwrap().unwrap();
        assert_eq!(report["loadProfile"],"soak");
        assert_eq!(report["curveCoverage"],json!({"profile":"soak","covered":false,"applicable":false,
            "clockLevels":3,"clockSpreadMhz":null,"samples":{"h":0,"m":3,"l":0},"reason":null,"cycleMs":null,"intensity":null}));
        assert_eq!(report["metrics"],json!({"gpuVoltageV":null}));
        let old=normalize_stability_report(&json!({"deviceKey":"gpu-a"}),&clock).unwrap().unwrap();
        assert!(old.get("loadProfile").is_none() && old.get("curveCoverage").is_none() && old.get("metrics").is_none());
    }

    #[test]
    fn autonomous_request_normalizes_with_default_seed_and_omitted_stays_soak() {
        let mut request=json!({"deviceKey":"gpu-a","cadenceMs":500,"durationSec":30});
        let omitted=normalize_stability_request(&request).unwrap();
        assert_eq!(omitted["loadProfile"],"soak");
        assert!(omitted.get("scheduleSeed").is_none(), "omitted profile must stay byte-identical: {omitted}");
        request["loadProfile"]=json!("autonomous");
        let defaulted=normalize_stability_request(&request).unwrap();
        assert_eq!(defaulted["loadProfile"],"autonomous");
        assert_eq!(defaulted["scheduleSeed"],json!(1));
        request["scheduleSeed"]=json!(42);
        assert_eq!(normalize_stability_request(&request).unwrap()["scheduleSeed"],json!(42));
        request["loadProfile"]=json!("soak");
        assert_eq!(normalize_stability_request(&request).unwrap()["scheduleSeed"],json!(42));
        for value in [json!(0),json!(-1),json!(1.5),json!("42"),json!(null),json!({})] {
            request["scheduleSeed"]=value;
            assert_eq!(normalize_stability_request(&request).unwrap_err(),"stability schedule seed is invalid");
        }
    }

    #[test]
    fn autonomous_report_segment_evidence_is_additive_and_legacy_loads() {
        let clock=Clock{ms:1000.0,iso:"fixed".into()};
        let element=json!({"mode":"load","segmentIndex":2,"dwellMs":30000,"meanPowerW":150.0,"maxPowerW":180.0,
            "meanUtilPct":90.0,"maxUtilPct":99.0,"freqMinMhz":2200.0,"freqMaxMhz":2600.0,"voltageMinV":0.9,"voltageMaxV":1.0,
            "throttleReasonsRaw":8,"throttleSeen":true,"artifactChecks":12,"uniqueBytesPerSec":123456.0,
            "verdict":"pass","failingGate":null,"freqFellDuringIdle":false,"extra":"dropped"});
        let input=json!({"deviceKey":"gpu-a","loadProfile":"autonomous","outcome":"passed","segmentEvidence":[element]});
        let report=normalize_stability_report(&input,&clock).unwrap().unwrap();
        assert_eq!(report["loadProfile"],"autonomous");
        assert_eq!(report["workloadProfile"],"autonomous");
        assert_eq!(report["scheduleSeed"],json!(1));
        assert_eq!(report["outcome"],"passed");
        let clean=report["segmentEvidence"][0].clone();
        assert!(clean.get("extra").is_none());
        assert_eq!(clean["throttleReasonsRaw"],json!(8));
        assert_eq!(clean["throttleSeen"],json!(true));
        assert_eq!(clean["artifactChecks"],json!(12));
        assert_eq!(normalize_stability_report(&report,&clock).unwrap().unwrap(),report);
        let mut inconclusive=input.clone();
        inconclusive["segmentEvidence"][0]["verdict"]=json!("inconclusive");
        inconclusive["segmentEvidence"][0]["failingGate"]=json!("not-measured");
        let report=normalize_stability_report(&inconclusive,&clock).unwrap().unwrap();
        assert_eq!(report["outcome"],"warning", "an inconclusive segment can never be a pass");
        let mut failed=input.clone();
        failed["segmentEvidence"][0]["verdict"]=json!("fail");
        let report=normalize_stability_report(&failed,&clock).unwrap().unwrap();
        assert_eq!(report["outcome"],"aborted", "a failed segment can never be a pass");
        let legacy=normalize_stability_report(&json!({"deviceKey":"gpu-a","outcome":"passed"}),&clock).unwrap().unwrap();
        assert!(legacy.get("segmentEvidence").is_none() && legacy.get("scheduleSeed").is_none() && legacy.get("loadProfile").is_none());
    }

    #[test]
    fn segment_copy_engine_diagnostics_round_trip_and_legacy_rows_stay_identical() {
        let clock=Clock{ms:1000.0,iso:"fixed".into()};
        let legacy=json!({
            "deviceKey":"gpu-a","loadProfile":"autonomous","outcome":"passed",
            "segmentEvidence":[{"mode":"load","segmentIndex":2,"dwellMs":30000,
                "meanPowerW":150.0,"artifactChecks":12,"verdict":"pass","failingGate":null}]
        });
        let legacy_report=normalize_stability_report(&legacy,&clock).unwrap().unwrap();
        let clean=&legacy_report["segmentEvidence"][0];
        assert!(clean.get("copyEnginePeakUtilPct").is_none(),"legacy row must not gain copy fields");
        assert!(clean.get("copyEngineSamples").is_none());
        assert!(clean.get("segmentCopies").is_none());
        let element=json!({"mode":"copy-engine","segmentIndex":4,"dwellMs":6000,
            "copyEnginePeakUtilPct":80.0,"copyEngineSamples":12,"segmentCopies":42,
            "verdict":"pass","failingGate":null,"extra":"dropped"});
        let input=json!({"deviceKey":"gpu-a","loadProfile":"autonomous","outcome":"passed",
            "segmentEvidence":[element]});
        let report=normalize_stability_report(&input,&clock).unwrap().unwrap();
        let clean=&report["segmentEvidence"][0];
        assert_eq!(clean["copyEnginePeakUtilPct"],json!(80.0));
        assert_eq!(clean["copyEngineSamples"],json!(12));
        assert_eq!(clean["segmentCopies"],json!(42));
        assert!(clean.get("extra").is_none());
        assert_eq!(normalize_stability_report(&report,&clock).unwrap().unwrap(),report,
            "re-normalization is idempotent");
    }

    #[test]
    fn segment_copy_engine_diagnostics_sanitize_invalid_values_to_null() {
        let clock=Clock{ms:1000.0,iso:"fixed".into()};
        for peak in [json!(100.1),json!(-0.1),json!("80"),json!("NaN"),json!(f64::NAN),
            json!({}),Value::Null] {
            let input=json!({"deviceKey":"gpu-a","outcome":"passed",
                "segmentEvidence":[{"mode":"copy-engine","verdict":"pass",
                    "copyEnginePeakUtilPct":peak}]});
            let report=normalize_stability_report(&input,&clock).unwrap().unwrap();
            assert_eq!(report["segmentEvidence"][0]["copyEnginePeakUtilPct"],Value::Null,
                "peak {peak}");
        }
        for value in [json!(-1),json!(1.5),json!("42"),json!(9_007_199_254_740_992u64),
            json!(u64::MAX),json!(f64::NAN),json!({}),Value::Null] {
            for key in ["copyEngineSamples","segmentCopies"] {
                let mut row=json!({"mode":"copy-engine","verdict":"pass"});
                row[key]=value.clone();
                let input=json!({"deviceKey":"gpu-a","outcome":"passed","segmentEvidence":[row]});
                let report=normalize_stability_report(&input,&clock).unwrap().unwrap();
                let clean=&report["segmentEvidence"][0];
                assert!(clean.get(key).is_some(),"{key} present in input stays present");
                assert_eq!(clean[key],Value::Null,"{key} {value}");
            }
        }
        let boundary=json!({"deviceKey":"gpu-a","outcome":"warning","segmentEvidence":[
            {"mode":"copy-engine","verdict":"inconclusive","failingGate":"copy-evidence",
                "copyEnginePeakUtilPct":0.0,"copyEngineSamples":0,"segmentCopies":0},
            {"mode":"copy-engine","verdict":"inconclusive","failingGate":"copy-evidence",
                "copyEnginePeakUtilPct":100.0,"copyEngineSamples":9_007_199_254_740_991u64,
                "segmentCopies":9_007_199_254_740_991u64},
            {"mode":"copy-engine","verdict":"inconclusive","failingGate":"copy-evidence",
                "copyEnginePeakUtilPct":Value::Null,"copyEngineSamples":Value::Null,
                "segmentCopies":Value::Null}
        ]});
        let report=normalize_stability_report(&boundary,&clock).unwrap().unwrap();
        let rows=report["segmentEvidence"].as_array().unwrap();
        assert_eq!(rows[0]["copyEnginePeakUtilPct"],json!(0.0));
        assert_eq!(rows[0]["copyEngineSamples"],json!(0));
        assert_eq!(rows[0]["segmentCopies"],json!(0));
        assert_eq!(rows[1]["copyEnginePeakUtilPct"],json!(100.0));
        assert_eq!(rows[1]["copyEngineSamples"],json!(9_007_199_254_740_991u64));
        assert_eq!(rows[1]["segmentCopies"],json!(9_007_199_254_740_991u64));
        assert_eq!(rows[2]["copyEnginePeakUtilPct"],Value::Null);
        assert_eq!(rows[2]["copyEngineSamples"],Value::Null);
        assert_eq!(rows[2]["segmentCopies"],Value::Null);
        assert_eq!(normalize_stability_report(&report,&clock).unwrap().unwrap(),report,
            "re-normalization is idempotent");
    }

    #[test]
    fn segment_verdicts_gate_the_classified_outcome() {
        let clean=json!({"sampleCount":10,"workloadEvidence":true,"artifactChecks":5,
            "segmentEvidence":[{"mode":"load","segmentIndex":0,"verdict":"pass"}]});
        assert_eq!(classify_stability_run(&clean)["outcome"],json!("passed"));
        let mut inconclusive=clean.clone();
        inconclusive["segmentEvidence"][0]["verdict"]=json!("inconclusive");
        assert_eq!(classify_stability_run(&inconclusive)["outcome"],json!("warning"));
        let mut failed=clean.clone();
        failed["segmentEvidence"][0]["verdict"]=json!("fail");
        assert_eq!(classify_stability_run(&failed)["outcome"],json!("aborted"));
        let mut unknown=clean.clone();
        unknown["segmentEvidence"][0]["verdict"]=json!("mystery");
        assert_ne!(classify_stability_run(&unknown)["outcome"],json!("passed"));
    }

    #[test]
    fn workload_evidence_is_whitelisted_and_legacy_fixture_stays_identical() {
        let clock=Clock{ms:1000.0,iso:"fixed".into()};
        let input=json!({"deviceKey":"gpu-a","workloadProfile":"unknown","workloadLevel":"X",
            "workloadLevelTicks":{"h":-4,"m":2.6,"l":8,"extra":99},
            "workloadCycleMs":"bad","workloadPlanIntensity":0.8,
            "curveCoverage":{"profile":"curve-sweep","covered":true,"applicable":true,
                "reason":"levels-too-few","clockLevels":9,"samples":{"h":1,"m":-1,"l":3},"extra":42},
            "metrics":{"gpuVoltageV":0.9,"throttle":{"power":true},"unknown":42}});
        let report=normalize_stability_report(&input,&clock).unwrap().unwrap();
        assert_eq!(report["loadProfile"],"soak");
        assert_eq!(report["workloadProfile"],"soak");
        assert_eq!(report["workloadLevel"],Value::Null);
        assert_eq!(report["workloadLevelTicks"],json!({"h":0,"m":3,"l":8}));
        assert_eq!(report["workloadCycleMs"],Value::Null);
        assert_eq!(report["workloadPlanIntensity"],json!(0.8));
        assert_eq!(report["curveCoverage"],json!({"profile":"curve-sweep","covered":true,"applicable":true,
            "reason":"levels-too-few","clockLevels":3,"clockSpreadMhz":null,
            "samples":{"h":1,"m":0,"l":3},"cycleMs":null,"intensity":null}));
        assert_eq!(report["metrics"],json!({"gpuVoltageV":0.9,"throttle":{"power":true}}));
        let defaults=normalize_stability_report(&json!({"deviceKey":"gpu-a","loadProfile":"soak",
            "workloadLevelTicks":null,"metrics":{"throttle":[]}}),&clock).unwrap().unwrap();
        assert_eq!(defaults["workloadLevelTicks"],json!({"h":0,"m":0,"l":0}));
        assert_eq!(defaults["workloadProfile"],"soak");
        assert_eq!(defaults["metrics"]["throttle"],Value::Null);
        let fixture:Value=serde_json::from_str(include_str!("fixtures/stability-contract.json")).unwrap();
        let fixture_clock=Clock{ms:fixture["nowMs"].as_f64().unwrap(),iso:fixture["nowIso"].as_str().unwrap().into()};
        let legacy=fixture["cases"].as_array().unwrap().iter().find(|case|
            case["op"]=="normalizeStabilityReport" && case["args"][0]["runId"]=="stress-report"
                && case["args"][0]["tdrCount"]==0).unwrap();
        assert_eq!(semantic_numbers(normalize_stability_report(&legacy["args"][0],&fixture_clock).unwrap().unwrap()),
            semantic_numbers(legacy["result"].clone()));
    }

    #[test]
    fn legacy_whea_record_arrays_normalize_to_counts_without_other_changes() {
        let fixture:Value=serde_json::from_str(include_str!("fixtures/stability-contract.json")).unwrap();
        let clock=Clock{ms:fixture["nowMs"].as_f64().unwrap(),iso:fixture["nowIso"].as_str().unwrap().into()};
        let case=fixture["cases"].as_array().unwrap().iter().find(|case|
            case["op"]=="normalizeStabilityReport" && case["args"][0]["runId"]=="stress-report"
                && case["args"][0]["tdrCount"]==0).unwrap();
        let mut legacy=case["args"][0].clone();
        let baseline=normalize_stability_report(&legacy,&clock).unwrap().unwrap();
        legacy["wheaRecords"]=json!([{"id":17},{"id":18}]);
        let mut converted=normalize_stability_report(&legacy,&clock).unwrap().unwrap();
        assert_eq!(converted["wheaRecords"],2);
        converted.as_object_mut().unwrap().remove("wheaRecords");
        assert_eq!(converted,baseline);
        for (input,expected) in [(json!([]),Some(0)),(json!(3),Some(3)),(json!(3.0),Some(3)),
            (json!(-1),None),(json!(2.5),None),(json!("2"),None),(json!({}),None),(Value::Null,None)] {
            legacy["wheaRecords"]=input;
            let report=normalize_stability_report(&legacy,&clock).unwrap().unwrap();
            assert_eq!(report.get("wheaRecords").and_then(Value::as_u64),expected);
        }
    }

    #[test]
    fn original_js_differential_normalization_classification_evidence_and_reports() {
        assert_eq!(STABILITY_CADENCE_DEFAULT_MS, 600);
        let fixture:Value=serde_json::from_str(include_str!("fixtures/stability-contract.json")).unwrap();
        let clock=Clock{ms:fixture["nowMs"].as_f64().unwrap(),iso:fixture["nowIso"].as_str().unwrap().into()};
        for (index,case) in fixture["cases"].as_array().unwrap().iter().enumerate(){
            let args=case["args"].as_array().unwrap();let op=case["op"].as_str().unwrap();let null=Value::Null;let first=args.first().unwrap_or(&null);
            let actual:Result<Value,String>=match op{
                "normalizeStableDeviceKey"=>Ok(json!(normalize_stable_device_key(first))),
                "clampCadenceMs"=>Ok(json!(clamp_cadence_ms(args.first()))),
                "clampDurationSec"=>Ok(json!(clamp_duration_sec(args.first()))),
                "normalizeStabilityRequest"=>normalize_stability_request(first),
                "normalizeTimestampMs"=>Ok(json!(normalize_timestamp_ms(args.first(),args.get(1),&clock))),
                "normalizeReceiptTimestampMs"=>Ok(json!(normalize_receipt_timestamp_ms(args.first(),args.get(1),&clock))),
                "normalizeStabilitySample"=>normalize_stability_sample(first,args.get(1),&clock),
                "workloadEvidenceOf"=>Ok(json!(workload_evidence_of(first))),
                "classifyStabilityRun"=>Ok(classify_stability_run(first)),
                "normalizeStabilityReport"=>normalize_stability_report(first,&clock).map(|v|v.unwrap_or(Value::Null)),
                _=>panic!("unknown oracle function"),
            };
            if case["rustRefusal"]==json!(true){assert!(actual.is_err(),"case {index} {op} must refuse split UTF16 surrogate");}
            else if let Some(error)=case.get("error"){assert_eq!(actual.unwrap_err(),error.as_str().unwrap(),"case {index} {op}");}
            else if op=="classifyStabilityRun" {
                // The taxonomy fields are additive on top of the oracle shape:
                // every legacy key is still compared exactly, then the new
                // fields are checked for their own contract.
                let actual=actual.unwrap();
                for (key,value) in case["result"].as_object().unwrap() {
                    assert_eq!(semantic_numbers(actual.get(key).cloned().unwrap_or(Value::Null)),
                        semantic_numbers(value.clone()),"case {index} {op} {key}");
                }
                assert!(matches!(actual["verdictClass"].as_str(),Some("pass"|"benign"|"inconclusive"|"setting"|"fatal")),"case {index} {op}");
                assert!(actual["verdictReasons"].is_array(),"case {index} {op}");
            }
            else{assert_eq!(semantic_numbers(actual.unwrap()),semantic_numbers(case["result"].clone()),"case {index} {op}");}
        }
    }

    #[test]
    fn no_workload_can_never_pass_and_missing_metrics_warn_before_error_precedence() {
        assert_eq!(classify_stability_run(&json!({"sampleCount":10,"workloadActive":true,"utilEvidenceCount":0}))["outcome"],json!("no-workload"));
        assert_eq!(classify_stability_run(&json!({"sampleCount":10,"workloadActive":true,"utilEvidenceCount":1,"missingSampleCount":1}))["outcome"],json!("warning"));
        assert_eq!(classify_stability_run(&json!({"sampleCount":10,"workloadEvidence":true,"cancelled":true,"unavailable":true}))["outcome"],json!("cancelled"));
    }

    #[test]
    fn zero_artifact_checks_warn_and_whea_unavailability_is_nonfatal() {
        // A completed, evidence-backed run with zero integrity checks did not
        // measure render integrity: "not measured" is never a pass.
        assert_eq!(classify_stability_run(&json!({
            "sampleCount":10,"workloadEvidence":true,"artifactChecks":0,
            "wheaAvailable":true,"wheaError":null}))["outcome"],json!("warning"));
        assert_eq!(classify_stability_run(&json!({
            "sampleCount":10,"workloadEvidence":true,"artifactChecks":12,
            "wheaAvailable":true,"wheaError":null}))["outcome"],json!("passed"));
        // Missing WHEA coverage is reported separately and does not decide the outcome.
        assert_eq!(classify_stability_run(&json!({
            "sampleCount":10,"workloadEvidence":true,"artifactChecks":12,
            "wheaAvailable":false,"wheaError":"access denied"}))["outcome"],json!("passed"));
        // Explicit healthy WHEA keeps the normal path.
        assert_eq!(classify_stability_run(&json!({
            "sampleCount":10,"workloadEvidence":true,"artifactChecks":12,
            "wheaAvailable":true,"wheaError":null,"wheaErrorCount":0}))["outcome"],json!("passed"));
    }

    #[test]
    fn whea_warning_and_coverage_round_trip_without_changing_old_reports() {
        let clock=Clock{ms:1000.25,iso:"fixed".into()};
        let raw=json!({"target":{"deviceKey":"gpu-a"},"whea":{
            "available":false,"checked":true,"stage":"display-baseline","reasonCode":"channel-unreadable",
            "error":"x".repeat(300),"records":0,"ignored":"secret",
            "coverage":{"samples":2,"failures":1,"firstFailureAtUnix":1,"lastFailureAtUnix":2,"continuous":false}},
            "wheaWarning":{"code":"whea-unreadable","stage":"display-baseline","reasonCode":"channel-unreadable","message":"y".repeat(300),"ignored":1}});
        let report=normalize_stability_report(&raw,&clock).unwrap().unwrap();
        assert_eq!(report["whea"]["stage"],"display-baseline");
        assert_eq!(report["whea"]["error"].as_str().unwrap().len(),240);
        assert_eq!(report["wheaWarning"]["message"].as_str().unwrap().len(),200);
        assert!(report["whea"].get("ignored").is_none());
        assert!(report["wheaWarning"].get("ignored").is_none());
        assert_eq!(report["wheaAvailable"],false);
        assert_eq!(report["wheaRecords"],0);
        assert_eq!(normalize_stability_report(&report,&clock).unwrap().unwrap(),report);
        let old=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"}}),&clock).unwrap().unwrap();
        assert!(old.get("whea").is_none() && old.get("wheaWarning").is_none());
    }

    #[test]
    fn driver_faults_sysman_resets_and_unreadable_fault_lanes_are_classified() {
        let base = json!({"sampleCount":10,"workloadEvidence":true,"artifactChecks":12,
            "wheaAvailable":true,"wheaError":null});
        // A Display driver fault fails the window.
        let mut fault = base.clone(); fault["driverFaultCount"]=json!(1);
        assert_eq!(classify_stability_run(&fault)["outcome"],json!("aborted"));
        // Clean recovery notices leave the run passed.
        let mut clean = base.clone(); clean["driverFaultCount"]=json!(0); clean["sysmanResetRequired"]=json!(false);
        assert_eq!(classify_stability_run(&clean)["outcome"],json!("passed"));
        // A Sysman reset requirement fails the window even with no TDR.
        let mut reset = base.clone(); reset["sysmanResetRequired"]=json!(true);
        assert_eq!(classify_stability_run(&reset)["outcome"],json!("aborted"));
        // A lane that ran but could not read is "not verified", never passed.
        let mut unreadable = base.clone(); unreadable["sysmanAvailable"]=json!(false);
        assert_eq!(classify_stability_run(&unreadable)["outcome"],json!("unavailable"));
        // An absent Sysman lane is not a failure.
        let mut absent = base.clone(); absent["sysmanAvailable"]=json!(true);
        assert_eq!(classify_stability_run(&absent)["outcome"],json!("passed"));
        // An interface the driver does not implement is a lane status, not a
        // verdict failure: the workload/WHEA/artifact gates still decide.
        let mut unsupported = base.clone();
        unsupported["sysmanAvailable"]=json!(false);
        unsupported["sysmanUnsupported"]=json!(true);
        assert_eq!(classify_stability_run(&unsupported)["outcome"],json!("passed"));
        // Degraded memory is a genuine Sysman fault: it still fails the window.
        let mut degraded = base.clone(); degraded["sysmanMemoryDegraded"]=json!(true);
        assert_eq!(classify_stability_run(&degraded)["outcome"],json!("aborted"));
        // A genuine device reset still fails even if the lane was readable.
        let mut reset_fault = base.clone();
        reset_fault["sysmanAvailable"]=json!(true); reset_fault["sysmanResetRequired"]=json!(true);
        assert_eq!(classify_stability_run(&reset_fault)["outcome"],json!("aborted"));
    }

    #[test]
    fn a_tdr_outranks_unavailable_and_never_files_as_missing_data() {
        // Zero samples or an explicit "unavailable" hint is missing data; a
        // device-removed event inside the window is hardware evidence and wins.
        assert_eq!(classify_stability_run(&json!({"sampleCount":0,"tdrCount":1}))["outcome"],json!("aborted"));
        assert_eq!(classify_stability_run(&json!({"sampleCount":0,"unavailable":true,"tdrCount":1}))["outcome"],json!("aborted"));
        assert_eq!(classify_stability_run(&json!({"sampleCount":10,"workloadEvidence":true,
            "artifactChecks":12,"wheaAvailable":false,"wheaError":"access denied",
            "tdrCount":1}))["outcome"],json!("aborted"));
        // A user cancel is still the user's own outcome.
        assert_eq!(classify_stability_run(&json!({"sampleCount":10,"cancelled":true,"tdrCount":1}))["outcome"],json!("cancelled"));
        // No TDR keeps the existing precedence.
        assert_eq!(classify_stability_run(&json!({"sampleCount":0,"unavailable":true}))["outcome"],json!("unavailable"));
    }

    #[test]
    fn the_tdr_policy_view_round_trips_through_the_report_whitelist() {
        use crate::backend::tdr_policy::{TdrState,TdrValues,TdrVerdict};
        let clock=Clock{ms:1000.25,iso:"fixed".into()};
        let unsafe_values=TdrValues{level:Some(3),delay_sec:Some(60),ddi_delay_sec:Some(60)};
        let verdict=TdrVerdict{state:TdrState::Unsafe,code:Some("tdr-policy-unsafe"),reboot_pending:true,
            effective:Some(unsafe_values),observed:Some(unsafe_values),
            reasons:vec!["TdrDelay=60s (> 5s)".into()],
            detail:"TDR policy is unsafe: TdrDelay=60s.".into()};
        let view=tdr_policy_view(Some(&verdict));
        assert_eq!(view["state"],json!("unsafe"));
        assert_eq!(view["code"],json!("tdr-policy-unsafe"));
        assert_eq!(view["rebootPending"],json!(true));
        assert_eq!(view["effective"]["delaySec"],json!(60));
        assert_eq!(view["observed"]["delaySec"],json!(60));
        assert_eq!(tdr_policy_warning(Some(&verdict)).unwrap().contains("unsafe"),true);

        let report=normalize_stability_report(&json!({
            "target":{"deviceKey":"gpu-a"},"outcome":"aborted",
            "tdrPolicy":view.clone(),"tdrPolicyState":"unsafe","tdrPolicyCode":"tdr-policy-unsafe",
            "tdrRebootPending":true,"tdrPolicyWarning":"TDR policy is unsafe: Windows may reset the GPU driver while this run is in progress.",
        }),&clock).unwrap().unwrap();
        assert_eq!(report["tdrPolicy"],view,"the object survives the whitelist byte for byte");
        assert_eq!(report["tdrPolicyState"],json!("unsafe"));
        assert_eq!(report["tdrPolicyCode"],json!("tdr-policy-unsafe"));
        assert_eq!(report["tdrRebootPending"],json!(true));
        assert!(report["tdrPolicyWarning"].as_str().is_some_and(|text|text.contains("may reset")));

        // The no-source view is still the full unknown shape, and it round-trips.
        let unknown=tdr_policy_view(None);
        assert_eq!(unknown["state"],json!("unknown"));
        assert_eq!(unknown["code"],json!("tdr-policy-unknown"));
        assert_eq!(unknown["effective"],Value::Null);
        assert_eq!(unknown["observed"],Value::Null);
        let persisted=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","tdrPolicy":unknown.clone()}),&clock).unwrap().unwrap();
        assert_eq!(persisted["tdrPolicy"],unknown);

        // An unknown state is dropped, never guessed from a partial record.
        let invalid=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","tdrPolicy":{"state":"maybe","code":null,"rebootPending":false,
                "effective":null,"observed":null,"reasons":[],"detail":""}}),&clock).unwrap().unwrap();
        assert!(invalid.get("tdrPolicy").is_none());
    }

    #[test]
    fn not_stressing_abort_details_round_trip_and_old_reports_are_unchanged() {
        let clock=Clock{ms:1000.25,iso:"fixed".into()};
        let old=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},"outcome":"aborted"}),&clock).unwrap().unwrap();
        assert!(old.get("abortDetails").is_none());
        assert_eq!(normalize_stability_report(&old,&clock).unwrap().unwrap(),old);
        let details=json!({"kind":"not-stressing","failedFloor":"meanPowerW","checks":183,
            "meanPowerW":52,"powerLimitW":217,"meanUtilPct":96,"ignored":"secret",
            "required":{"meanPowerFraction":0.35,"checks":150,"extra":99}});
        let report=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"aborted","abortDetails":details}),&clock).unwrap().unwrap();
        assert_eq!(report["abortDetails"]["failedFloor"],json!("meanPowerW"));
        assert_eq!(report["abortDetails"]["required"]["checks"],json!(150.0));
        assert!(report["abortDetails"].get("ignored").is_none());
        assert!(report["abortDetails"]["required"].get("extra").is_none());
        assert_eq!(normalize_stability_report(&report,&clock).unwrap().unwrap(),report);
    }

    #[test]
    fn report_keeps_host_diagnostics_when_recorded_and_omits_them_otherwise() {
        let clock=Clock{ms:1000.25,iso:"fixed".into()};
        let recorded=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"aborted","finishCleanupMs":42,"deviceLostDuringApply":1,
            "exitReason":"close-failed"}),&clock).unwrap().unwrap();
        assert_eq!(recorded["finishCleanupMs"],json!(42.0));
        assert_eq!(recorded["deviceLostDuringApply"],json!(1.0));
        assert_eq!(recorded["exitReason"],json!("close-failed"));

        // Absent and invalid values are omitted, never zero-filled or guessed.
        let absent=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed"}),&clock).unwrap().unwrap();
        for key in ["finishCleanupMs","deviceLostDuringApply","exitReason"] {
            assert!(absent.get(key).is_none(),"absent {key} must not serialize: {absent}");
        }
        let invalid=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","finishCleanupMs":-5,"deviceLostDuringApply":"1","exitReason":""}),&clock).unwrap().unwrap();
        for key in ["finishCleanupMs","deviceLostDuringApply","exitReason"] {
            assert!(invalid.get(key).is_none(),"invalid {key} must not serialize: {invalid}");
        }

        // Driver-fault and Sysman evidence round-trip through the whitelist.
        let fault=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"aborted","driverFaultCount":1,
            "driverFaults":[{"id":4101,"recordId":900,"time":"t","message":"m"}],
            "sysman":{"available":true,"checked":true,"bdf":"0000:03:00.0","reset":1,
                "repaired":false,"requiresReset":true,"memory":{"health":1,"label":"ok"}}}),&clock).unwrap().unwrap();
        assert_eq!(fault["driverFaultCount"],json!(1.0));
        assert_eq!(fault["driverFaults"][0]["id"],json!(4101.0));
        assert_eq!(fault["driverFaults"][0]["recordId"],json!(900.0));
        assert_eq!(fault["sysman"]["requiresReset"],json!(true));
        assert_eq!(fault["sysman"]["bdf"],json!("0000:03:00.0"));
        assert_eq!(fault["sysman"]["memory"]["label"],json!("ok"));
    }

    #[test]
    fn report_serializes_stress_counters_only_when_valid() {
        let clock=Clock{ms:1000.25,iso:"fixed".into()};
        let target=json!({"target":{"deviceKey":"gpu-a"},"outcome":"aborted",
            "tdrCount":1,"artifactErrorCount":2,"artifactChecks":5,"workloadThreadFinished":true});
        let report=normalize_stability_report(&target,&clock).unwrap().unwrap();
        assert_eq!(report["outcome"],json!("aborted"));
        assert_eq!(report["tdrCount"],json!(1.0));
        assert_eq!(report["artifactErrorCount"],json!(2.0));
        assert_eq!(report["artifactChecks"],json!(5.0));
        assert_eq!(report["workloadThreadFinished"],json!(true));

        // The three live workload counters and the VRAM source survive the
        // whitelist additively.
        let observability=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","workloadFramesInFlight":2,"workloadSweepPasses":256,
            "workloadBandwidthBytesPerSec":349000000000u64,"vramTempSource":"lhm"}),&clock).unwrap().unwrap();
        assert_eq!(observability["workloadFramesInFlight"],json!(2.0));
        assert_eq!(observability["workloadSweepPasses"],json!(256.0));
        assert_eq!(observability["workloadBandwidthBytesPerSec"],json!(349000000000.0));
        assert_eq!(observability["vramTempSource"],json!("lhm"));
        let invalid_source=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","vramTempSource":"nvml"}),&clock).unwrap().unwrap();
        assert!(invalid_source.get("vramTempSource").is_none());

        // A clean run keeps all three explicit zeros and a false thread flag.
        let clean=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},"outcome":"passed",
            "tdrCount":0,"artifactErrorCount":0,"artifactChecks":0,"workloadThreadFinished":false}),&clock).unwrap().unwrap();
        assert_eq!(clean["tdrCount"],json!(0.0));
        assert_eq!(clean["artifactErrorCount"],json!(0.0));
        assert_eq!(clean["artifactChecks"],json!(0.0));
        assert_eq!(clean["workloadThreadFinished"],json!(false));

        // The WHEA verdict basis is the delta; the lifetime total is kept too.
        let whea=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","wheaErrorCount":4,"wheaDelta":0}),&clock).unwrap().unwrap();
        assert_eq!(whea["wheaErrorCount"],json!(4.0));
        assert_eq!(whea["wheaDelta"],json!(0.0));
        for invalid in [json!(-1),json!("0"),Value::Null] {
            let report=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
                "wheaDelta":invalid}),&clock).unwrap().unwrap();
            assert!(report.get("wheaDelta").is_none(),"invalid wheaDelta must not serialize: {report}");
        }

        // Negative, non-numeric and absent values are rejected: the fields are
        // evidence counts, not free-form numbers to clamp.
        for (tdr,artifacts,checks,finished) in [
            (json!(-1),json!(false),json!(-3),json!("true")),
            (json!("1"),json!("2"),json!("3"),json!(1)),
            (Value::Null,Value::Null,Value::Null,Value::Null),
        ] {
            let report=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
                "tdrCount":tdr,"artifactErrorCount":artifacts,"artifactChecks":checks,
                "workloadThreadFinished":finished}),&clock).unwrap().unwrap();
            assert!(report.get("tdrCount").is_none(),"invalid tdrCount must not serialize: {report}");
            assert!(report.get("artifactErrorCount").is_none(),"invalid artifactErrorCount must not serialize: {report}");
            assert!(report.get("artifactChecks").is_none(),"invalid artifactChecks must not serialize: {report}");
            assert!(report.get("workloadThreadFinished").is_none(),"invalid workloadThreadFinished must not serialize: {report}");
        }
    }

    /// AC7/H8: the probe cadence and its worst observed wait round-trip through
    /// the persisted report, and a report written before they existed keeps its
    /// exact shape. Out-of-range values are dropped, never clamped into a claim.
    #[test]
    fn the_probe_cadence_and_its_worst_wait_normalize_additively() {
        let clock=Clock{ms:1000.25,iso:"fixed".into()};
        let report=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"aborted","abortReason":"not-stressing",
            "workloadProbeInterval":1,"workloadProbeWaitMsMax":2400,
            "probeCoverage":{"checks":4,"checksPerSec":0.4,"checksPerSecRaw":0.396,"elapsedSec":24.5,"elapsedSecRaw":24.51,"probeInterval":1,"probeWaitMsMax":2400}}),
            &clock).unwrap().unwrap();
        assert_eq!(report["workloadProbeInterval"],json!(1.0));
        assert_eq!(report["workloadProbeWaitMsMax"],json!(2400.0));
        assert_eq!(report["probeCoverage"],json!({"checks":4.0,"checksPerSec":0.4,"checksPerSecRaw":0.396,"elapsedSec":24.5,"elapsedSecRaw":24.51,
            "probeInterval":1.0,"probeWaitMsMax":2400.0}));
        assert_eq!(report["abortReason"],json!("not-stressing"));

        // An old report has neither field and normalizes to exactly its own shape.
        let old=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","probeCoverage":{"checks":3}}),&clock).unwrap().unwrap();
        assert!(old.get("workloadProbeInterval").is_none(),"{old}");
        assert!(old.get("workloadProbeWaitMsMax").is_none(),"{old}");
        assert_eq!(old["probeCoverage"],json!({"checks":3.0}));

        // Out of range or non-numeric: omitted, never coerced into evidence.
        let bad=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","workloadProbeInterval":999,"workloadProbeWaitMsMax":-5,
            "probeCoverage":{"checks":1,"probeInterval":-1,"probeWaitMsMax":"1200"}}),
            &clock).unwrap().unwrap();
        assert!(bad.get("workloadProbeInterval").is_none(),"{bad}");
        assert!(bad.get("workloadProbeWaitMsMax").is_none(),"{bad}");
        assert_eq!(bad["probeCoverage"],json!({"checks":1.0}));
    }
    #[test]
    fn the_probe_window_and_probe_coverage_round_trip_without_losing_their_shape() {
        let clock=Clock{ms:1000.25,iso:"fixed".into()};
        // A run that ended inside a readback keeps the window and its wait; the
        // coverage object is still computed next to it.
        let report=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","artifactChecks":3,
            "workloadProbeInFlight":true,"workloadProbeWaitMs":240,
            "probeCoverage":{"checks":3,"checksPerSec":1.5,"windowSec":2}}),&clock).unwrap().unwrap();
        assert_eq!(report["workloadProbeInFlight"],json!(true));
        assert_eq!(report["workloadProbeWaitMs"],json!(240.0));
        assert_eq!(report["probeCoverage"],json!({"checks":3.0,"checksPerSec":1.5,"windowSec":2.0}));

        // A clean finish keeps the explicit zero/false pair.
        let clean=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","workloadProbeInFlight":false,"workloadProbeWaitMs":0}),&clock).unwrap().unwrap();
        assert_eq!(clean["workloadProbeInFlight"],json!(false));
        assert_eq!(clean["workloadProbeWaitMs"],json!(0.0));

        // Invalid values are omitted, never coerced or clamped.
        let invalid=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","workloadProbeInFlight":"false","workloadProbeWaitMs":-1}),&clock).unwrap().unwrap();
        assert!(invalid.get("workloadProbeInFlight").is_none(),"{invalid}");
        assert!(invalid.get("workloadProbeWaitMs").is_none(),"{invalid}");
    }

    /// The coverage unit and the first-failure attribution are additive report
    /// fields: a stored run can now say whether the band probe or the exact-ALU
    /// oracle failed and which target/band/tick it came from. Old reports keep
    /// their exact shape, and out-of-vocabulary values are dropped, not clamped.
    #[test]
    fn the_probe_cycle_and_artifact_failure_attribution_normalize_additively() {
        let clock=Clock{ms:1000.25,iso:"fixed".into()};
        let report=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"aborted","abortReason":"artifact-error",
            "workloadArtifactFailure":{"bandProbeFailed":true,"aluOracleFailed":false,
                "bandProbeMismatchedBytes":1,"aluOracleMismatchedBytes":0,
                "target":279,"bandStart":256,"bandTick":4,"tick":7,"seed":42},
            "probeCoverage":{"checks":47,"cycleSubmissions":188,"cycleChecks":47}}),
            &clock).unwrap().unwrap();
        assert_eq!(report["workloadArtifactFailure"],json!({
            "bandProbeFailed":true,"aluOracleFailed":false,
            "bandProbeMismatchedBytes":1.0,"aluOracleMismatchedBytes":0.0,
            "target":279.0,"bandStart":256.0,"bandTick":4.0,"tick":7.0,"seed":42.0}));
        assert_eq!(report["probeCoverage"],json!({"checks":47.0,"cycleSubmissions":188.0,"cycleChecks":47.0}));
        // Re-normalising the stored shape is byte-identical.
        assert_eq!(normalize_stability_report(&report,&clock).unwrap().unwrap(),report);

        // A non-boolean flag and an unbounded cycle are not evidence: dropped.
        let bad=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed",
            "workloadArtifactFailure":{"bandProbeFailed":"yes","target":-1,"seed":1e30},
            "probeCoverage":{"checks":1,"cycleSubmissions":99999}}),
            &clock).unwrap().unwrap();
        assert!(bad.get("workloadArtifactFailure").is_none(),"{bad}");
        assert!(bad["probeCoverage"].get("cycleSubmissions").is_none(),"{bad}");
    }

    /// AC-A7: the probe residency contract and the run's VRAM temperature are
    /// additive report fields. The coverage counters keep their meaning; the
    /// mode/lag/bands/targets say *how* the readback reached DRAM.
    #[test]
    fn the_vram_temperature_and_probe_residency_round_trip_additively() {
        let clock=Clock{ms:1000.25,iso:"fixed".into()};
        let report=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","artifactChecks":9,"vramTempSource":"igcl","vramTempC":71.5,
            "probeCoverage":{"checks":9,"checksPerSec":2.4,"windowSec":60,"elapsedSec":3.8,
                "mode":"lagged-dram","lagSubmissions":2,"bandsPerCheck":4,"verificationTargets":4,
                "computeOracle":"exact-alu","aluBands":1}}),
            &clock).unwrap().unwrap();
        assert_eq!(report["vramTempC"],json!(71.5));
        assert_eq!(report["vramTempSource"],json!("igcl"));
        assert_eq!(report["probeCoverage"],json!({
            "checks":9.0,"checksPerSec":2.4,"windowSec":60.0,"elapsedSec":3.8,
            "mode":"lagged-dram","lagSubmissions":2.0,"bandsPerCheck":4.0,"verificationTargets":4.0,
            "computeOracle":"exact-alu","aluBands":1.0,
        }));
        // The compute-side mode is a closed vocabulary too: an invented value is
        // dropped, and an out-of-range band count is not clamped into a claim.
        let unknown_oracle=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","probeCoverage":{"checks":1,"computeOracle":"guessed","aluBands":99}}),
            &clock).unwrap().unwrap();
        assert!(unknown_oracle["probeCoverage"].get("computeOracle").is_none(),"{unknown_oracle}");
        assert!(unknown_oracle["probeCoverage"].get("aluBands").is_none(),"{unknown_oracle}");
        // "not-measured" is a first-class value, not an omission: a report must
        // be able to say the ALU was not measured instead of saying nothing.
        let not_measured=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","probeCoverage":{"checks":1,"computeOracle":"not-measured","aluBands":0}}),
            &clock).unwrap().unwrap();
        assert_eq!(not_measured["probeCoverage"]["computeOracle"],json!("not-measured"));
        assert_eq!(not_measured["probeCoverage"]["aluBands"],json!(0.0));
        // Re-normalising the stored shape is byte-identical.
        assert_eq!(normalize_stability_report(&report,&clock).unwrap().unwrap(),report);

        // A null (never sampled) temperature is omitted, never zero-filled.
        let absent=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","vramTempC":Value::Null}),&clock).unwrap().unwrap();
        assert!(absent.get("vramTempC").is_none(),"{absent}");
        // The mode enum is clamped to the published vocabulary.
        let unknown=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","probeCoverage":{"checks":1,"mode":"l2-cached"}}),&clock).unwrap().unwrap();
        assert!(unknown["probeCoverage"].get("mode").is_none(),"{unknown}");
        // Counts are bounded sanity values, never free-form.
        let absurd=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","probeCoverage":{"checks":1,"bandsPerCheck":9999,
                "verificationTargets":-4,"lagSubmissions":1}}),&clock).unwrap().unwrap();
        assert!(absurd["probeCoverage"].get("bandsPerCheck").is_none(),"{absurd}");
        assert!(absurd["probeCoverage"].get("verificationTargets").is_none(),"{absurd}");
        assert_eq!(absurd["probeCoverage"]["lagSubmissions"],json!(1.0));
    }

    /// AC4: the submit thread's error text survives persistence, bounded and on
    /// one line.
    #[test]
    fn the_workload_error_survives_bounded_and_sanitized() {
        let clock=Clock{ms:1000.25,iso:"fixed".into()};
        let report=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"aborted","workloadErrors":1,
            "workloadError":"D3D11 device hung (0x887a0006) during the stability workload"}),
            &clock).unwrap().unwrap();
        assert_eq!(report["workloadErrors"],json!(1.0));
        assert_eq!(report["workloadError"],
            json!("D3D11 device hung (0x887a0006) during the stability workload"));

        // Control characters are stripped and the text is bounded at 240 UTF-16
        // units, so a multi-line driver message cannot break a report row.
        let long=format!("head\n\r\u{0}\u{7}tail {}", "x".repeat(400));
        let bounded=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"aborted","workloadError":long}),&clock).unwrap().unwrap();
        let text=bounded["workloadError"].as_str().unwrap();
        assert!(text.starts_with("headtail xxx"),"{text}");
        assert!(!text.chars().any(char::is_control),"control characters survived: {text}");
        assert!(text.encode_utf16().count()<=240,"{}",text.encode_utf16().count());

        // An empty or control-only message is omitted, not stored as "".
        for empty in [json!(""), json!("\n\t\u{0}")] {
            let report=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
                "outcome":"aborted","workloadError":empty}),&clock).unwrap().unwrap();
            assert!(report.get("workloadError").is_none(),"{report}");
        }
        // A negative error count is refused like every other evidence counter.
        let invalid=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"aborted","workloadErrors":-2}),&clock).unwrap().unwrap();
        assert!(invalid.get("workloadErrors").is_none(),"{invalid}");
    }

    #[test]
    fn report_keeps_the_vram_aggregate_and_the_bandwidth_basis() {
        let clock=Clock{ms:1000.25,iso:"fixed".into()};
        let report=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed",
            "metricStats":{
                "powerW":{"count":2,"min":90,"mean":100,"max":110},
                "vramTempC":{"count":2,"min":60,"mean":63,"max":66},
                // An aggregate with no samples is omitted, never zero-filled.
                "currentTempC":{"count":0,"min":null,"mean":null,"max":null}
            },
            "workloadBandwidthBasis":"issued",
            "workloadUniqueBytes":54_000_000_000u64,
            "workloadUniqueBytesPerSec":262_000_000_000u64,
            "workloadUniqueBytesBasis":"unique",
            "workloadUniqueBytesExceedsPeak":false,
            "workloadPeakBytesPerSec":456_000_000_000u64}),&clock).unwrap().unwrap();
        // The VRAM aggregate survives persistence in the same shape as the others.
        assert_eq!(report["metricStats"]["vramTempC"],json!({"count":2.0,"min":60.0,"mean":63.0,"max":66.0}));
        assert_eq!(report["metricStats"]["powerW"]["mean"],json!(100.0));
        assert!(report["metricStats"].get("currentTempC").is_none());
        // The legacy counter's basis travels with it through the allowlist.
        assert_eq!(report["workloadBandwidthBasis"],json!("issued"));
        assert_eq!(report["workloadUniqueBytes"],json!(54_000_000_000.0));
        assert_eq!(report["workloadUniqueBytesPerSec"],json!(262_000_000_000.0));
        assert_eq!(report["workloadUniqueBytesBasis"],json!("unique"));
        assert_eq!(report["workloadUniqueBytesExceedsPeak"],json!(false));
        assert_eq!(report["workloadPeakBytesPerSec"],json!(456_000_000_000.0));

        // An unknown basis is refused rather than echoed into a report where it
        // could be read as a DRAM measurement.
        let unknown=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","workloadBandwidthBasis":"dram",
            "workloadUniqueBytesBasis":"issued"}),&clock).unwrap().unwrap();
        assert!(unknown.get("workloadBandwidthBasis").is_none());
        assert!(unknown.get("workloadUniqueBytesBasis").is_none());
        // Only a real boolean survives; a string is not coerced.
        let coerced=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","workloadUniqueBytesExceedsPeak":"true"}),&clock).unwrap().unwrap();
        assert!(coerced.get("workloadUniqueBytesExceedsPeak").is_none());
    }

    #[test]
    fn sample_metrics_are_strict_while_request_and_counters_coerce_numbers() {
        let clock=Clock{ms:1000.25,iso:"fixed".into()};
        let raw=json!({"sample":{"t":123,"utilPct":"80","tempC":"60","powerW":"100"},"fpsSample":{"fps":"60"}});let original=raw.clone();
        let normalized=normalize_stability_sample(&raw,None,&clock).unwrap();
        assert!(normalized["utilPct"].is_null());assert!(normalized["temperatureC"].is_null());assert!(normalized["powerW"].is_null());assert!(normalized["fps"].is_null());
        assert_eq!(normalized["sourceTimestampMs"],json!(123000.0));assert_eq!(raw,original);
        assert_eq!(clamp_cadence_ms(Some(&json!("400"))),Some(400));assert!(workload_evidence_of(&json!({"sampleCount":"10","foregroundCount":"1","presentEvidenceCount":"8"})));
    }

    #[test]
    fn the_request_echoes_the_abort_target_and_refuses_an_unknown_one() {
        let request=|extra:Value|{
            let mut payload=json!({"deviceKey":"gpu-a","cadenceMs":500,"durationSec":30});
            if let Some(map)=payload.as_object_mut(){if let Some(extra)=extra.as_object(){for (key,value) in extra{map.insert(key.clone(),value.clone());}}}
            payload
        };
        let normalized=normalize_stability_request(&request(json!({}))).unwrap();
        assert_eq!(normalized["onAbort"],json!("none"));
        assert_eq!(normalized["validation"],json!(false));
        for target in ["none","restore-lkg","reset-default"] {
            let normalized=normalize_stability_request(&request(json!({"onAbort":target}))).unwrap();
            assert_eq!(normalized["onAbort"],json!(target));
        }
        // A non-boolean is not an opt-in; an explicit null target is a present
        // unsupported value and is refused (only an omitted field defaults).
        let normalized=normalize_stability_request(&request(json!({"validation":"true"}))).unwrap();
        assert_eq!(normalized["validation"],json!(false));
        assert_eq!(normalized["onAbort"],json!("none"));
        assert_eq!(normalize_stability_request(&request(json!({"onAbort":null}))).unwrap_err(),
            "stability abort target is invalid");
        assert_eq!(normalize_stability_request(&request(json!({"onAbort":"restore-everything"}))).unwrap_err(),
            "stability abort target is invalid");
        assert_eq!(normalize_stability_request(&request(json!({"onAbort":7}))).unwrap_err(),
            "stability abort target is invalid");
    }

    #[test]
    fn the_revert_block_round_trips_through_the_report_whitelist() {
        let clock=Clock{ms:1000.25,iso:"fixed".into()};
        let report=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"aborted","revertState":"reverted","reverted":true,
            "revertTarget":"stock","revertError":null,
            "onAbort":"reset-default","validation":true}),&clock).unwrap().unwrap();
        assert_eq!(report["onAbort"],json!("reset-default"));
        assert_eq!(report["validation"],json!(true));
        assert_eq!(report["revertState"],json!("reverted"));
        assert_eq!(report["reverted"],json!(true));
        assert_eq!(report["revertTarget"],json!("stock"));
        assert_eq!(report["revertError"],Value::Null);
        // Re-normalising the stored shape is byte-identical.
        assert_eq!(normalize_stability_report(&report,&clock).unwrap().unwrap(),report);

        // An unknown enum is clamped and a non-boolean/null-looking value is
        // never invented; the error is bounded like every other diagnostic.
        let clamped=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"aborted","revertState":"exploded","reverted":"true",
            "revertTarget":"bios","revertError":"x".repeat(400)}),&clock).unwrap().unwrap();
        assert_eq!(clamped["revertState"],json!("none"));
        assert_eq!(clamped["reverted"],Value::Null);
        assert_eq!(clamped["revertTarget"],Value::Null);
        assert_eq!(clamped["revertError"].as_str().unwrap().encode_utf16().count(),240);

        // A report that predates the field set keeps its exact old shape.
        let legacy=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},"outcome":"passed"}),&clock).unwrap().unwrap();
        for key in ["revertState","reverted","revertTarget","revertError"] {
            assert!(legacy.get(key).is_none(),"legacy report must not gain {key}: {legacy}");
        }
    }

    #[test]
    fn the_lkg_bookkeeping_error_round_trips_only_when_present() {
        let clock=Clock{ms:1000.25,iso:"fixed".into()};
        let report=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","lkgError":"tuning-lkg.json is corrupt"}),&clock).unwrap().unwrap();
        assert_eq!(report["lkgError"],json!("tuning-lkg.json is corrupt"));
        assert_eq!(normalize_stability_report(&report,&clock).unwrap().unwrap(),report,
            "the persisted shape re-normalises byte-identically");
        // Bounded like every other diagnostic string.
        let bounded=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "outcome":"passed","lkgError":"x".repeat(400)}),&clock).unwrap().unwrap();
        assert_eq!(bounded["lkgError"].as_str().unwrap().encode_utf16().count(),240);
        // Absent (or empty) never invents the field.
        for input in [json!({"target":{"deviceKey":"gpu-a"},"outcome":"passed"}),
            json!({"target":{"deviceKey":"gpu-a"},"outcome":"passed","lkgError":""})] {
            let clean=normalize_stability_report(&input,&clock).unwrap().unwrap();
            assert!(clean.get("lkgError").is_none(),"absence must stay absent: {clean}");
        }
    }

    #[test]
    fn verdict_taxonomy_matrix_keeps_outcome_and_class_consistent() {
        // Every row is a representative native outcome. `exception` marks the
        // taxonomy's documented N/A cases: a plain cancel has no finding, and a
        // workload-error or unattributed abort is a host gap (inconclusive),
        // so it is the one class outside {fatal,setting} for an abort.
        let base=json!({"sampleCount":10,"workloadEvidence":true,"artifactChecks":12});
        let with=|extra:Value|{
            let mut input=base.clone();
            for (key,value) in extra.as_object().unwrap() { input[key]=value.clone(); }
            input
        };
        let rows:Vec<(Value,&str,&str,bool)>=vec![
            (base.clone(),"passed","pass",false),
            (with(json!({"freshSampleCount":7})),"warning","inconclusive",false),
            (with(json!({"missingSampleCount":1})),"warning","inconclusive",false),
            (with(json!({"allocationComplete":false})),"warning","inconclusive",false),
            (with(json!({"artifactChecks":0})),"warning","inconclusive",false),
            (with(json!({"driverErrorCount":1})),"warning","benign",false),
            (with(json!({"thresholdBreaches":1})),"warning","setting",false),
            (with(json!({"wheaErrorCount":1})),"warning","fatal",false),
            (with(json!({"tdrCount":1})),"aborted","fatal",false),
            (with(json!({"aborted":true,"abortReason":"workload-hung"})),"aborted","setting",false),
            (with(json!({"aborted":true,"abortReason":"tdr"})),"aborted","fatal",false),
            (with(json!({"aborted":true,"abortReason":"workload-error"})),"aborted","inconclusive",true),
            (with(json!({"aborted":true})),"aborted","inconclusive",true),
            (with(json!({"sysmanResetRequired":true})),"aborted","fatal",false),
            (with(json!({"driverFaultCount":1})),"aborted","fatal",false),
            (with(json!({"segmentEvidence":[{"mode":"load","segmentIndex":0,"verdict":"fail","failingGate":"tdr"}]})),"aborted","fatal",false),
            (with(json!({"segmentEvidence":[{"mode":"load","segmentIndex":0,"verdict":"fail","failingGate":"artifact"}]})),"aborted","setting",false),
            (with(json!({"unavailable":true})),"unavailable","inconclusive",false),
            (with(json!({"sampleCount":0})),"unavailable","inconclusive",false),
            (with(json!({"workloadEvidence":false,"sampleCount":10})),"no-workload","inconclusive",false),
            (with(json!({"sysmanAvailable":false})),"unavailable","benign",false),
            (with(json!({"cancelled":true})),"cancelled","pass",true),
            (with(json!({"segmentEvidence":[{"mode":"copy-engine","segmentIndex":0,"verdict":"inconclusive","failingGate":"copy-evidence"}]})),"warning","benign",false),
            // An acknowledged render fault: the run may complete, never pass.
            (with(json!({"renderFaultCount":1})),"warning","inconclusive",false),
            // A render-fault abort is a host gap, so it joins the documented
            // inconclusive-abort exception instead of claiming fatal evidence.
            (with(json!({"aborted":true,"abortReason":"render-fault","renderFaultCount":1})),"aborted","inconclusive",true),
        ];
        for (input,outcome,class,exception) in rows {
            let verdict=classify_stability_run(&input);
            assert_eq!(verdict["outcome"],json!(outcome),"outcome for {input}");
            assert_eq!(verdict["verdictClass"],json!(class),"class for {input}");
            if !exception {
                assert_eq!(verdict["outcome"]==json!("passed"),verdict["verdictClass"]==json!("pass"),
                    "passed iff pass for {input}");
                if verdict["outcome"]==json!("aborted") {
                    assert!(matches!(class,"fatal"|"setting"),"an abort is fatal or setting: {input}");
                }
            }
        }
    }

    #[test]
    fn finding_class_precedence_is_the_maximum() {
        assert!(StabilityClass::Fatal>StabilityClass::Setting);
        assert!(StabilityClass::Setting>StabilityClass::Inconclusive);
        assert!(StabilityClass::Inconclusive>StabilityClass::Benign);
        assert!(StabilityClass::Benign>StabilityClass::Pass);
        let base=json!({"sampleCount":10,"workloadEvidence":true,"artifactChecks":12,"driverErrorCount":1});
        let class=|extra:Value|{
            let mut input=base.clone();
            for (key,value) in extra.as_object().unwrap() { input[key]=value.clone(); }
            classify_stability_run(&input)["verdictClass"].clone()
        };
        assert_eq!(class(json!({})),json!("benign"),"a benign finding alone is benign");
        assert_eq!(class(json!({"segmentEvidence":[{"mode":"load","segmentIndex":0,"verdict":"fail","failingGate":"artifact"}]})),
            json!("setting"),"benign + artifact gate is setting");
        assert_eq!(class(json!({"tdrCount":1})),json!("fatal"),"benign + tdr is fatal");
        assert_eq!(class(json!({"thresholdBreaches":1})),json!("setting"),"benign + threshold is setting");
    }

    #[test]
    fn copy_engine_segments_are_benign_only_for_their_own_evidence_gap() {
        let input=json!({"sampleCount":10,"workloadEvidence":true,"artifactChecks":12,
            "segmentEvidence":[{"mode":"copy-engine","segmentIndex":0,"verdict":"inconclusive","failingGate":"copy-evidence"}]});
        let verdict=classify_stability_run(&input);
        assert_eq!(verdict["outcome"],json!("warning"));
        assert_eq!(verdict["verdictClass"],json!("benign"));
        assert_eq!(verdict["verdictReasons"],json!([{"code":"segment-copy-evidence","class":"benign"}]));
        let judged=json!({"sampleCount":10,"workloadEvidence":true,"artifactChecks":12,
            "segmentEvidence":[{"mode":"copy-engine","segmentIndex":0,"verdict":"pass",
                "copyEnginePeakUtilPct":80.0,"segmentCopies":42}]});
        let verdict=classify_stability_run(&judged);
        assert_eq!(verdict["outcome"],json!("passed"));
        assert_eq!(verdict["verdictClass"],json!("pass"));
        assert_eq!(verdict["verdictReasons"],json!([]));
    }

    #[test]
    fn host_measurement_gaps_are_inconclusive() {
        for extra in [json!({"missingSampleCount":1}),json!({"freshSampleCount":7}),
            json!({"allocationComplete":false}),json!({"artifactChecks":0})] {
            let mut input=json!({"sampleCount":10,"workloadEvidence":true,"artifactChecks":12});
            for (key,value) in extra.as_object().unwrap() { input[key]=value.clone(); }
            let verdict=classify_stability_run(&input);
            assert_eq!(verdict["outcome"],json!("warning"),"{extra}");
            assert_eq!(verdict["verdictClass"],json!("inconclusive"),"{extra}");
        }
    }

    #[test]
    fn whea_and_tdr_findings_are_fatal_and_ordered() {
        let whea=classify_stability_run(&json!({"sampleCount":10,"workloadEvidence":true,"artifactChecks":12,"wheaErrorCount":1}));
        assert_eq!(whea["outcome"],json!("warning"));
        assert_eq!(whea["verdictClass"],json!("fatal"));
        assert_eq!(whea["verdictReasons"],json!([{"code":"whea","class":"fatal"}]));
        let tdr=classify_stability_run(&json!({"sampleCount":10,"workloadEvidence":true,"artifactChecks":12,"tdrCount":1}));
        assert_eq!(tdr["outcome"],json!("aborted"));
        assert_eq!(tdr["verdictClass"],json!("fatal"));
        assert_eq!(tdr["verdictReasons"],json!([{"code":"tdr","class":"fatal"}]));
        let both=classify_stability_run(&json!({"sampleCount":10,"workloadEvidence":true,"artifactChecks":12,"tdrCount":1,"wheaErrorCount":1}));
        assert_eq!(both["verdictReasons"],json!([{"code":"tdr","class":"fatal"},{"code":"whea","class":"fatal"}]));
    }

    #[test]
    fn idle_segments_are_benign_at_the_edges_and_inconclusive_mid_run() {
        let edge=classify_stability_run(&json!({"sampleCount":10,"workloadEvidence":true,"artifactChecks":12,
            "segmentEvidence":[{"mode":"idle","segmentIndex":0,"verdict":"inconclusive"}]}));
        assert_eq!(edge["verdictClass"],json!("benign"));
        let mid=classify_stability_run(&json!({"sampleCount":10,"workloadEvidence":true,"artifactChecks":12,
            "segmentEvidence":[
                {"mode":"load","segmentIndex":0,"verdict":"pass","artifactChecks":5,"meanPowerW":100.0,"meanUtilPct":90.0},
                {"mode":"idle","segmentIndex":1,"verdict":"inconclusive"},
                {"mode":"load","segmentIndex":2,"verdict":"pass","artifactChecks":5,"meanPowerW":100.0,"meanUtilPct":90.0}]}));
        assert_eq!(mid["verdictClass"],json!("inconclusive"));
    }

    #[test]
    fn verdict_reasons_dedupe_by_code_cap_at_eight_and_keep_precedence() {
        let verdict=classify_stability_run(&json!({
            "sampleCount":10,"workloadEvidence":true,
            "tdrCount":1,"aborted":true,"abortReason":"whea",
            "wheaErrorCount":2,"driverFaultCount":1,"sysmanResetRequired":true,
            "sysmanAvailable":false,"artifactChecks":0,"freshSampleCount":1,
            "missingSampleCount":2,"driverErrorCount":1,"thresholdBreaches":1,
            "allocationComplete":false,
            "segmentEvidence":[
                {"mode":"load","segmentIndex":0,"verdict":"fail","failingGate":"artifact"},
                {"mode":"idle","segmentIndex":1,"verdict":"inconclusive"},
                {"mode":"load","segmentIndex":2,"verdict":"pass","artifactChecks":5,"meanPowerW":100.0,"meanUtilPct":90.0}
            ]
        }));
        assert_eq!(verdict["verdictClass"],json!("fatal"));
        let reasons=verdict["verdictReasons"].as_array().unwrap();
        assert_eq!(reasons.len(),8,"the list is capped");
        let codes:Vec<&str>=reasons.iter().map(|row|row["code"].as_str().unwrap()).collect();
        assert_eq!(codes,["tdr","whea","sysman-unreadable","sysman-reset","driver-fault",
            "artifact","segment-idle-mid","artifact-checks-zero"]);
        let unique:HashSet<&str>=codes.iter().copied().collect();
        assert_eq!(unique.len(),codes.len(),"no duplicate code survives");
    }

    #[test]
    fn segment_summary_names_the_first_non_pass_segment() {
        let rows=json!([
            {"mode":"load","segmentIndex":0,"verdict":"pass","failingGate":null},
            {"mode":"copy-engine","segmentIndex":1,"verdict":"inconclusive","failingGate":"copy-evidence"},
            {"mode":"load","segmentIndex":2,"verdict":"fail","failingGate":"tdr"}
        ]);
        assert_eq!(first_non_pass_segment(Some(&rows)),Some(json!({
            "mode":"copy-engine","verdict":"inconclusive","failingGate":"copy-evidence","segmentIndex":1})));
        assert_eq!(first_non_pass_segment(Some(&json!([{"mode":"load","verdict":"pass"}]))),None);
        assert_eq!(first_non_pass_segment(None),None);
        assert_eq!(first_non_pass_segment(Some(&json!([{"mode":"mystery"}]))),Some(json!({
            "mode":"mystery","verdict":"inconclusive","failingGate":null,"segmentIndex":0})),
            "a row without a verdict is never assumed a pass");
    }

    #[test]
    fn legacy_report_without_taxonomy_fields_normalizes_unchanged() {
        let clock=Clock{ms:1000.0,iso:"fixed".into()};
        let legacy=json!({"target":{"deviceKey":"gpu-a"},"outcome":"warning","sampleCount":10,
            "freshSampleCount":9,"thresholdBreaches":1,"driverErrorCount":0,"wheaErrorCount":0,
            "segmentEvidence":[{"mode":"load","segmentIndex":0,"verdict":"pass","artifactChecks":12,
                "meanPowerW":100.0,"meanUtilPct":90.0}]});
        let report=normalize_stability_report(&legacy,&clock).unwrap().unwrap();
        for key in ["verdictClass","verdictReasons","segmentSummary"] {
            assert!(report.get(key).is_none(),"legacy report must not gain {key}: {report}");
        }
        assert_eq!(normalize_stability_report(&report,&clock).unwrap().unwrap(),report,
            "re-normalization is byte-identical");
    }

    #[test]
    fn verdict_taxonomy_round_trips_through_the_report_whitelist() {
        let clock=Clock{ms:1000.0,iso:"fixed".into()};
        let report=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},"outcome":"warning",
            "verdictClass":"setting",
            "verdictReasons":[
                {"code":"threshold","class":"fatal"},
                {"code":"host free text","class":"fatal"},
                {"code":"threshold","class":"setting"},
                {"code":"driver-sampler-errors","class":"benign"}],
            "segmentSummary":{"mode":"load","segmentIndex":3,"verdict":"fail","failingGate":"tdr","extra":1}}),
            &clock).unwrap().unwrap();
        assert_eq!(report["verdictClass"],json!("setting"));
        assert_eq!(report["verdictReasons"],json!([
            {"code":"threshold","class":"setting"},
            {"code":"driver-sampler-errors","class":"benign"}]));
        assert_eq!(report["segmentSummary"],json!({
            "mode":"load","verdict":"fail","failingGate":"tdr","segmentIndex":3}));
        assert_eq!(normalize_stability_report(&report,&clock).unwrap().unwrap(),report,
            "the persisted shape re-normalizes byte-identically");
        // A stored pass is raised to the strongest persisted reason, never kept.
        let raised=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "verdictClass":"pass","verdictReasons":[{"code":"tdr","class":"pass"}]}),&clock).unwrap().unwrap();
        assert_eq!(raised["verdictClass"],json!("fatal"));
        assert_eq!(raised["verdictReasons"],json!([{"code":"tdr","class":"fatal"}]),
            "the class is derived from the code, never trusted from the row");
        // An invalid class is inconclusive, never a pass.
        let invalid=normalize_stability_report(&json!({"target":{"deviceKey":"gpu-a"},
            "verdictClass":"excellent"}),&clock).unwrap().unwrap();
        assert_eq!(invalid["verdictClass"],json!("inconclusive"));
    }
}
