//! Pure Stability Lab request, telemetry, evidence, and report contract.
use serde_json::{json,Map,Value};
use std::collections::HashSet;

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
    let mut normalized=json!({"deviceKey":key,"cadenceMs":cadence,"durationSec":duration});
    if let Some(probe)=probe { normalized["probeInterval"]=json!(probe); }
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
    Ok(json!({"sampledAtMs":received,"receivedAtMs":received,"sourceTimestampMs":source,"sample":normalized,"utilPct":util,"temperatureC":temp,"powerW":power,
        "fps":fps,"present":fps.is_some_and(|f|f>=30.0),"foreground":foreground,"readError":read_error,"driverError":driver_error}))
}
pub fn workload_evidence_of(counters:&Value)->bool {
    let count=numeric_or_zero(counters.get("sampleCount")).max(0.0);
    let util=numeric_or_zero(counters.get("utilEvidenceCount"));
    if counters.get("workloadActive")==Some(&Value::Bool(true))&&count>0.0&&util>0.0{return true;}
    if count==0.0{return false;}let required=(count*0.8).ceil();
    numeric_or_zero(counters.get("foregroundCount"))>0.0&&(numeric_or_zero(counters.get("presentEvidenceCount"))>=required||util>=required)
}
pub fn classify_stability_run(input:&Value)->Value {
    let count=numeric_or_zero(input.get("sampleCount")).max(0.0);
    let missing=numeric_or_zero(nullish(input,&["missingSampleCount","missingMetricsCount"])).max(0.0);
    let fresh=nullish(input,&["freshSampleCount"]).map(|v|numeric_or_zero(Some(v))).unwrap_or(count-missing);
    let fresh=if fresh.is_nan(){0.0}else{fresh.max(0.0)};
    let evidence=input.get("workloadEvidence")==Some(&Value::Bool(true))||workload_evidence_of(input);
    let hint=input.get("outcomeHint").and_then(Value::as_str);
    let outcome=if input.get("cancelled")==Some(&Value::Bool(true))||hint==Some("cancelled"){"cancelled"}
        else if input.get("aborted")==Some(&Value::Bool(true))||hint==Some("aborted"){"aborted"}
        else if input.get("unavailable")==Some(&Value::Bool(true))||hint==Some("unavailable")||count==0.0{"unavailable"}
        else if !evidence{"no-workload"}
        // A WHEA monitor that could not be read is NOT a clean zero: the run
        // has no hardware-error evidence, so it can never be "passed".
        else if input.get("wheaAvailable")==Some(&Value::Bool(false))||input.get("wheaError").is_some_and(|v|!v.is_null()){"unavailable"}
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
        // Zero artifact checks means the integrity probe never ran; that is
        // "not measured", never a pass.
        // A MISSING key is a legacy caller (absence = unknown, not zero); the
        // live runtime always sends the explicit counter.
        else if input.get("artifactChecks").is_some_and(|value|numeric_or_zero(Some(value))<=0.0){"warning"}
        else if fresh/count<0.8||missing>0.0||numeric_or_zero(input.get("driverErrorCount"))>0.0||numeric_or_zero(input.get("thresholdBreaches"))>0.0||numeric_or_zero(input.get("wheaErrorCount"))>0.0||input.get("allocationComplete")==Some(&Value::Bool(false)){"warning"}
        else{"passed"};
    let mut seen=HashSet::new();let missing_metrics:Vec<String>=input["missingMetrics"].as_array().into_iter().flatten().map(js_string).filter(|s|seen.insert(s.clone())).take(32).collect();
    json!({"outcome":outcome,"workloadEvidence":evidence,"freshSampleCount":fresh,"sampleCount":count,"freshRatio":if count!=0.0{fresh/count}else{0.0},"missingMetrics":missing_metrics,
        "thresholdBreaches":numeric_or_zero(input.get("thresholdBreaches")).max(0.0),"driverErrorCount":numeric_or_zero(input.get("driverErrorCount")).max(0.0),"wheaErrorCount":numeric_or_zero(input.get("wheaErrorCount")).max(0.0)})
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
    if let Some(reason)=report.get("abortReason").and_then(Value::as_str) {
        normalized["abortReason"]=json!(slice(reason,80)?);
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
    for key in ["workloadSubmits","workloadDraws","workloadCopies",
        "workloadFramesInFlight","workloadSweepPasses","workloadBandwidthBytesPerSec",
        "workloadUniqueBytes","workloadUniqueBytesPerSec","workloadPeakBytesPerSec"] {
        if let Some(value)=finite(report.get(key)).filter(|value|*value>=0.0) {
            normalized[key]=json!(js_round(value));
        }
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
    // The run WHEA delta is the verdict basis; the lifetime total stays in
    // `wheaErrorCount`. Present only when the producer measured one.
    if let Some(value)=finite(report.get("wheaDelta")).filter(|value|*value>=0.0) {
        normalized["wheaDelta"]=json!(js_round(value));
    }
    if let Some(value)=report.get("wheaAvailable").and_then(Value::as_bool) {
        normalized["wheaAvailable"]=json!(value);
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
        if let Some(value)=finite(coverage.get("windowSec")).filter(|value|*value>=0.0) { clean.insert("windowSec".into(),json!(js_round(value))); }
        if !clean.is_empty() { normalized["probeCoverage"]=Value::Object(clean); }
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
    Ok(Some(normalized))
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Clock {ms:f64,iso:String}
    impl StabilityClock for Clock{fn now_ms(&self)->f64{self.ms}fn now_iso(&self)->&str{&self.iso}}
    fn semantic_numbers(value:Value)->Value {match value{Value::Number(n)=>json!(n.as_f64().unwrap()),Value::Array(a)=>Value::Array(a.into_iter().map(semantic_numbers).collect()),Value::Object(o)=>Value::Object(o.into_iter().map(|(k,v)|(k,semantic_numbers(v))).collect()),other=>other}}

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
    fn zero_artifact_checks_can_never_pass_and_whea_unavailable_cannot_pass() {
        // A completed, evidence-backed run with zero integrity checks did not
        // measure render integrity: "not measured" is never a pass.
        assert_eq!(classify_stability_run(&json!({
            "sampleCount":10,"workloadEvidence":true,"artifactChecks":0,
            "wheaAvailable":true,"wheaError":null}))["outcome"],json!("warning"));
        assert_eq!(classify_stability_run(&json!({
            "sampleCount":10,"workloadEvidence":true,"artifactChecks":12,
            "wheaAvailable":true,"wheaError":null}))["outcome"],json!("passed"));
        // An unreadable WHEA monitor is missing evidence, not a clean zero.
        assert_eq!(classify_stability_run(&json!({
            "sampleCount":10,"workloadEvidence":true,"artifactChecks":12,
            "wheaAvailable":false,"wheaError":"access denied"}))["outcome"],json!("unavailable"));
        // Explicit healthy WHEA keeps the normal path.
        assert_eq!(classify_stability_run(&json!({
            "sampleCount":10,"workloadEvidence":true,"artifactChecks":12,
            "wheaAvailable":true,"wheaError":null,"wheaErrorCount":0}))["outcome"],json!("passed"));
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
}
