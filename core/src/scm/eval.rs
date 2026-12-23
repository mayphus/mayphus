use super::builtins::eval_builtin;
use super::parse::{parse_sexp, Sexp};
use super::{load_program, GateDecision, ScmProgram, ScmTool};
use crate::store::NodeStore;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

pub type PeerToolCaller = Arc<
    dyn Fn(Option<String>, String, Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>
        + Send
        + Sync,
>;
pub type GateChecker = Arc<dyn Fn(&str, &str) -> GateDecision + Send + Sync>;
pub type MemorySyncNotifier = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct ScmRuntimeCtx {
    pub data_dir: PathBuf,
    pub node_id: String,
    pub gemini_api_key: String,
    pub gemini_memory_model: String,
    pub deepinfra_api_key: String,
    pub deepinfra_base_url: String,
    pub deepinfra_model: String,
    pub admin_token: String,
    pub allow_shell: bool,
    pub http: reqwest::Client,
    pub store: Arc<NodeStore>,
    pub peer_caller: Option<PeerToolCaller>,
    pub gate_checker: Option<GateChecker>,
    pub memory_notifier: Option<MemorySyncNotifier>,
}

const DEFAULT_MAX_EVAL_STEPS: usize = 100_000;
const DEFAULT_MAX_EVAL_DEPTH: usize = 256;

pub const KNOWN_SCM_SPECIAL_FORMS: &[&str] = &[
    "do", "begin", "lambda", "fn", "defmacro", "quasiquote", "try", "catch",
    "import", "define", "if", "cond", "else", "and", "or", "when", "let",
    "quote", "map", "filter",
];

#[derive(Debug, Clone)]
struct EvalBudget {
    steps: usize,
    max_steps: usize,
}

impl EvalBudget {
    fn new() -> Self {
        Self {
            steps: 0,
            max_steps: DEFAULT_MAX_EVAL_STEPS,
        }
    }

    fn tick(&mut self) -> Result<(), String> {
        self.steps += 1;
        if self.steps > self.max_steps {
            return Err("scm evaluation step limit exceeded".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub enum Val {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    List(Vec<Val>),
    Dict(BTreeMap<String, Val>),
    Lambda {
        name: Option<String>,
        params: Vec<String>,
        body: Vec<Sexp>,
        env: HashMap<String, Val>,
    },
    Macro {
        name: String,
        params: Vec<String>,
        body: Vec<Sexp>,
        env: HashMap<String, Val>,
    },
}

impl Val {
    pub fn to_json(&self) -> Value {
        match self {
            Val::Null => Value::Null,
            Val::Bool(b) => Value::Bool(*b),
            Val::Num(n) => json!(*n),
            Val::Str(s) => Value::String(s.clone()),
            Val::List(items) => Value::Array(items.iter().map(Val::to_json).collect()),
            Val::Dict(map) => {
                let mut obj = serde_json::Map::new();
                for (k, v) in map {
                    obj.insert(k.clone(), v.to_json());
                }
                Value::Object(obj)
            }
            Val::Lambda { name, .. } => {
                Value::String(format!("<lambda:{}>", name.as_deref().unwrap_or("anon")))
            }
            Val::Macro { name, .. } => Value::String(format!("<macro:{name}>")),
        }
    }

    pub fn from_json(v: &Value) -> Self {
        match v {
            Value::Null => Val::Null,
            Value::Bool(b) => Val::Bool(*b),
            Value::Number(n) => Val::Num(n.as_f64().unwrap_or(0.0)),
            Value::String(s) => Val::Str(s.clone()),
            Value::Array(arr) => Val::List(arr.iter().map(Val::from_json).collect()),
            Value::Object(obj) => {
                let mut map = BTreeMap::new();
                for (k, val) in obj {
                    map.insert(k.clone(), Val::from_json(val));
                }
                Val::Dict(map)
            }
        }
    }

    pub fn as_str(&self) -> String {
        match self {
            Val::Null => String::new(),
            Val::Bool(b) => b.to_string(),
            Val::Num(n) => {
                if n.fract() == 0.0 {
                    format!("{}", *n as i64)
                } else {
                    n.to_string()
                }
            }
            Val::Str(s) => s.clone(),
            Val::List(_) | Val::Dict(_) | Val::Lambda { .. } | Val::Macro { .. } => {
                self.to_json().to_string()
            }
        }
    }

    pub fn as_num(&self) -> f64 {
        match self {
            Val::Num(n) => *n,
            Val::Str(s) => s.trim().parse::<f64>().unwrap_or(0.0),
            Val::Bool(b) => if *b { 1.0 } else { 0.0 },
            _ => 0.0,
        }
    }

    pub fn is_truthy(&self) -> bool {
        !matches!(self, Val::Null | Val::Bool(false))
    }
}


pub async fn eval_scm_block(
    body: &[Sexp],
    bindings: &[(&str, Val)],
    ctx: &ScmRuntimeCtx,
) -> Result<Value, String> {
    let prog = load_program(&ctx.data_dir);
    eval_scm_block_with_prog(&prog, body, bindings, ctx).await
}

pub async fn eval_scm_block_with_prog(
    prog: &ScmProgram,
    body: &[Sexp],
    bindings: &[(&str, Val)],
    ctx: &ScmRuntimeCtx,
) -> Result<Value, String> {
    let mut env = HashMap::new();
    let mut budget = EvalBudget::new();
    for def in &prog.defs {
        let _ = eval_expr(def, &mut env, ctx, &mut budget, 0).await?;
    }
    for (k, v) in bindings {
        env.insert((*k).to_string(), v.clone());
    }
    let mut last = Val::Null;
    for expr in body {
        last = eval_expr(expr, &mut env, ctx, &mut budget, 0).await?;
    }
    Ok(last.to_json())
}

pub async fn eval_scm_tool(
    tool: &ScmTool,
    args: &Value,
    ctx: &ScmRuntimeCtx,
) -> Result<Value, String> {
    let prog = load_program(&ctx.data_dir);
    eval_scm_tool_with_prog(&prog, tool, args, ctx).await
}

pub async fn eval_scm_tool_with_prog(
    prog: &ScmProgram,
    tool: &ScmTool,
    args: &Value,
    ctx: &ScmRuntimeCtx,
) -> Result<Value, String> {
    let mut env = HashMap::new();
    let mut budget = EvalBudget::new();
    for def in &prog.defs {
        let _ = eval_expr(def, &mut env, ctx, &mut budget, 0).await?;
    }
    for p in &tool.params {
        let v = args.get(&p.name).map(Val::from_json).unwrap_or(Val::Null);
        env.insert(p.name.clone(), v);
    }
    let mut last = Val::Null;
    for expr in &tool.body {
        last = eval_expr(expr, &mut env, ctx, &mut budget, 0).await?;
    }
    Ok(last.to_json())
}

pub async fn eval_scm_string(code: &str, ctx: &ScmRuntimeCtx) -> Result<Value, String> {
    let prog = load_program(&ctx.data_dir);
    eval_scm_string_with_prog(&prog, code, ctx).await
}

pub async fn eval_scm_string_with_prog(
    prog: &ScmProgram,
    code: &str,
    ctx: &ScmRuntimeCtx,
) -> Result<Value, String> {
    let mut env = HashMap::new();
    let mut budget = EvalBudget::new();
    for def in &prog.defs {
        let _ = eval_expr(def, &mut env, ctx, &mut budget, 0).await?;
    }
    let exprs = parse_sexp(code)?;
    let mut last = Val::Null;
    for expr in &exprs {
        last = eval_expr(expr, &mut env, ctx, &mut budget, 0).await?;
    }
    Ok(last.to_json())
}

fn eval_expr<'a>(
    expr: &'a Sexp,
    env: &'a mut HashMap<String, Val>,
    ctx: &'a ScmRuntimeCtx,
    budget: &'a mut EvalBudget,
    depth: usize,
) -> Pin<Box<dyn Future<Output = Result<Val, String>> + Send + 'a>> {
    Box::pin(async move {
        if depth > DEFAULT_MAX_EVAL_DEPTH {
            return Err("scm recursion depth limit exceeded".into());
        }
        let mut owned_expr = expr.clone();
        let mut owned_env: Option<HashMap<String, Val>> = None;

        loop {
            budget.tick()?;
            let cur_env: &mut HashMap<String, Val> = match owned_env.as_mut() {
                Some(e) => e,
                None => env,
            };

            match owned_expr {
                Sexp::Str(s) => return Ok(Val::Str(s)),
                Sexp::Atom(a) => {
                    return if a == "true" || a == "#t" {
                        Ok(Val::Bool(true))
                    } else if a == "false" || a == "#f" {
                        Ok(Val::Bool(false))
                    } else if a == "null" || a == "nil" {
                        Ok(Val::Null)
                    } else if let Ok(n) = a.parse::<f64>() {
                        Ok(Val::Num(n))
                    } else {
                        Ok(cur_env.get(&a).cloned().unwrap_or(Val::Str(a)))
                    };
                }
                Sexp::List(items) => {
                    if items.is_empty() {
                        return Ok(Val::List(vec![]));
                    }
                    let Sexp::Atom(ref head) = items[0] else {
                        let callable = eval_expr(&items[0], cur_env, ctx, budget, depth + 1).await?;
                        let mut args = Vec::with_capacity(items.len() - 1);
                        for sub in &items[1..] {
                            args.push(eval_expr(sub, cur_env, ctx, budget, depth + 1).await?);
                        }
                        if let Val::Lambda {
                            name,
                            params,
                            mut body,
                            env: mut clos_env,
                        } = callable
                        {
                            if body.is_empty() {
                                return Ok(Val::Null);
                            }
                            if let Some(ref fn_name) = name {
                                clos_env.insert(
                                    fn_name.clone(),
                                    Val::Lambda {
                                        name: name.clone(),
                                        params: params.clone(),
                                        body: body.clone(),
                                        env: clos_env.clone(),
                                    },
                                );
                            }
                            for (i, p) in params.iter().enumerate() {
                                clos_env.insert(p.clone(), args.get(i).cloned().unwrap_or(Val::Null));
                            }
                            let last = body.pop().unwrap();
                            for e in &body {
                                let _ = eval_expr(e, &mut clos_env, ctx, budget, depth + 1).await?;
                            }
                            owned_expr = last;
                            owned_env = Some(clos_env);
                            continue;
                        }
                        return apply_callable(callable, args, ctx, budget, depth + 1).await;
                    };
                    match head.as_str() {
                        "do" | "begin" => {
                            if items.len() == 1 {
                                return Ok(Val::Null);
                            }
                            for sub in &items[1..items.len() - 1] {
                                let _ = eval_expr(sub, cur_env, ctx, budget, depth + 1).await?;
                            }
                            owned_expr = items.into_iter().last().unwrap();
                            continue;
                        }
                        "lambda" | "fn" => {
                            if items.len() < 3 {
                                return Err("lambda requires (params...) and body".into());
                            }
                            let Sexp::List(param_list) = &items[1] else {
                                return Err("lambda params must be a list".into());
                            };
                            let mut params = Vec::new();
                            for p in param_list {
                                let Sexp::Atom(name) = p else {
                                    return Err("lambda param must be symbol".into());
                                };
                                params.push(name.clone());
                            }
                            return Ok(Val::Lambda {
                                name: None,
                                params,
                                body: items[2..].to_vec(),
                                env: cur_env.clone(),
                            });
                        }
                        "defmacro" => {
                            if items.len() < 3 {
                                return Err("defmacro requires (name params...) and body".into());
                            }
                            let Sexp::List(sig) = &items[1] else {
                                return Err("defmacro signature must be a list".into());
                            };
                            let Some(Sexp::Atom(mac_name)) = sig.first() else {
                                return Err("defmacro name must be symbol".into());
                            };
                            let mut params = Vec::new();
                            for p in &sig[1..] {
                                let Sexp::Atom(pname) = p else {
                                    return Err("defmacro param must be symbol".into());
                                };
                                params.push(pname.clone());
                            }
                            let mac = Val::Macro {
                                name: mac_name.clone(),
                                params,
                                body: items[2..].to_vec(),
                                env: cur_env.clone(),
                            };
                            cur_env.insert(mac_name.clone(), mac.clone());
                            return Ok(mac);
                        }
                        "quasiquote" => {
                            let target = items.get(1).ok_or_else(|| "quasiquote requires arg".to_string())?;
                            return eval_quasiquote(target, cur_env, ctx, budget, depth + 1).await;
                        }
                        "try" => {
                            if items.len() < 2 {
                                return Err("try requires body".into());
                            }
                            let mut catch_clause: Option<(String, Vec<Sexp>)> = None;
                            let mut try_end = items.len();
                            if let Some(Sexp::List(last)) = items.last() {
                                if matches!(last.first(), Some(Sexp::Atom(a)) if a == "catch")
                                    && last.len() >= 3
                                {
                                    if let Sexp::Atom(err_var) = &last[1] {
                                        catch_clause = Some((err_var.clone(), last[2..].to_vec()));
                                        try_end -= 1;
                                    }
                                }
                            }
                            let mut try_res: Result<Val, String> = Ok(Val::Null);
                            for sub in &items[1..try_end] {
                                match eval_expr(sub, cur_env, ctx, budget, depth + 1).await {
                                    Ok(v) => try_res = Ok(v),
                                    Err(e) => {
                                        try_res = Err(e);
                                        break;
                                    }
                                }
                            }
                            return match try_res {
                                Ok(v) => Ok(v),
                                Err(err_msg) => {
                                    if let Some((err_var, handler)) = catch_clause {
                                        let mut child = cur_env.clone();
                                        child.insert(err_var, Val::Str(err_msg));
                                        let mut last = Val::Null;
                                        for h in &handler {
                                            last = eval_expr(h, &mut child, ctx, budget, depth + 1)
                                                .await?;
                                        }
                                        Ok(last)
                                    } else {
                                        Err(err_msg)
                                    }
                                }
                            };
                        }
                        "import" => {
                            let Some(arg) = items.get(1) else {
                                return Err("import requires filename".into());
                            };
                            let fname = eval_expr(arg, cur_env, ctx, budget, depth + 1)
                                .await?
                                .as_str();
                            if fname.is_empty() || fname.contains("..") || Path::new(&fname).is_absolute() {
                                return Err(format!("invalid import path: {fname}"));
                            }
                            let base_canon = std::fs::canonicalize(&ctx.data_dir)
                                .map_err(|e| format!("import base dir: {e}"))?;
                            let full = ctx.data_dir.join(&fname);
                            let full_canon = std::fs::canonicalize(&full)
                                .map_err(|e| format!("import {fname}: {e}"))?;
                            if !full_canon.starts_with(&base_canon) {
                                return Err(format!("import path escapes data dir: {fname}"));
                            }
                            let raw = tokio::fs::read_to_string(&full_canon)
                                .await
                                .map_err(|e| format!("import {fname}: {e}"))?;
                            let mod_exprs = parse_sexp(&raw)?;
                            let mut last = Val::Null;
                            for me in &mod_exprs {
                                last = eval_expr(me, cur_env, ctx, budget, depth + 1).await?;
                            }
                            return Ok(last);
                        }
                        "define" => {
                            if items.len() < 3 {
                                return Err("define requires name and value".into());
                            }
                            match &items[1] {
                                Sexp::Atom(var) => {
                                    let val = eval_expr(&items[2], cur_env, ctx, budget, depth + 1)
                                        .await?;
                                    cur_env.insert(var.clone(), val.clone());
                                    return Ok(val);
                                }
                                Sexp::List(sig) if !sig.is_empty() => {
                                    let Sexp::Atom(fn_name) = &sig[0] else {
                                        return Err("define function name must be symbol".into());
                                    };
                                    let mut params = Vec::new();
                                    for p in &sig[1..] {
                                        let Sexp::Atom(pname) = p else {
                                            return Err("define param must be symbol".into());
                                        };
                                        params.push(pname.clone());
                                    }
                                    let lam = Val::Lambda {
                                        name: Some(fn_name.clone()),
                                        params,
                                        body: items[2..].to_vec(),
                                        env: cur_env.clone(),
                                    };
                                    cur_env.insert(fn_name.clone(), lam.clone());
                                    return Ok(lam);
                                }
                                _ => return Err("invalid define target".into()),
                            }
                        }
                        "if" => {
                            if items.len() < 3 {
                                return Err("if requires condition and then-branch".into());
                            }
                            let cond =
                                eval_expr(&items[1], cur_env, ctx, budget, depth + 1).await?;
                            if cond.is_truthy() {
                                owned_expr = items[2].clone();
                                continue;
                            } else if items.len() >= 4 {
                                owned_expr = items[3].clone();
                                continue;
                            } else {
                                return Ok(Val::Null);
                            }
                        }
                        "cond" => {
                            let mut next_expr: Option<Sexp> = None;
                            for clause in &items[1..] {
                                let Sexp::List(pair) = clause else {
                                    return Err("cond clause must be a list".into());
                                };
                                if pair.is_empty() {
                                    continue;
                                }
                                let is_else = matches!(&pair[0], Sexp::Atom(a) if a == "else");
                                let matched = if is_else {
                                    true
                                } else {
                                    eval_expr(&pair[0], cur_env, ctx, budget, depth + 1)
                                        .await?
                                        .is_truthy()
                                };
                                if matched {
                                    if pair.len() <= 1 {
                                        return Ok(Val::Bool(true));
                                    }
                                    for sub in &pair[1..pair.len() - 1] {
                                        let _ = eval_expr(sub, cur_env, ctx, budget, depth + 1)
                                            .await?;
                                    }
                                    next_expr = Some(pair.last().unwrap().clone());
                                    break;
                                }
                            }
                            if let Some(ne) = next_expr {
                                owned_expr = ne;
                                continue;
                            }
                            return Ok(Val::Null);
                        }
                        "and" => {
                            if items.len() == 1 {
                                return Ok(Val::Bool(true));
                            }
                            for sub in &items[1..items.len() - 1] {
                                let v = eval_expr(sub, cur_env, ctx, budget, depth + 1).await?;
                                if !v.is_truthy() {
                                    return Ok(Val::Bool(false));
                                }
                            }
                            owned_expr = items.into_iter().last().unwrap();
                            continue;
                        }
                        "or" => {
                            if items.len() == 1 {
                                return Ok(Val::Bool(false));
                            }
                            for sub in &items[1..items.len() - 1] {
                                let v = eval_expr(sub, cur_env, ctx, budget, depth + 1).await?;
                                if v.is_truthy() {
                                    return Ok(v);
                                }
                            }
                            owned_expr = items.into_iter().last().unwrap();
                            continue;
                        }
                        "when" => {
                            if items.len() < 3 {
                                return Err("when requires condition and body".into());
                            }
                            let cond =
                                eval_expr(&items[1], cur_env, ctx, budget, depth + 1).await?;
                            if cond.is_truthy() {
                                for sub in &items[2..items.len() - 1] {
                                    let _ =
                                        eval_expr(sub, cur_env, ctx, budget, depth + 1).await?;
                                }
                                owned_expr = items.into_iter().last().unwrap();
                                continue;
                            } else {
                                return Ok(Val::Null);
                            }
                        }
                        "let" => {
                            if items.len() < 3 {
                                return Err("let requires bindings and body".into());
                            }
                            let Sexp::List(bindings) = &items[1] else {
                                return Err("let bindings must be a list".into());
                            };
                            let mut child = cur_env.clone();
                            for b in bindings {
                                let Sexp::List(pair) = b else {
                                    return Err("let binding must be (var val)".into());
                                };
                                if pair.len() != 2 {
                                    return Err("let binding must have 2 elements".into());
                                }
                                let Sexp::Atom(var) = &pair[0] else {
                                    return Err("let var must be symbol".into());
                                };
                                let val = eval_expr(&pair[1], &mut child, ctx, budget, depth + 1)
                                    .await?;
                                child.insert(var.clone(), val);
                            }
                            for sub in &items[2..items.len() - 1] {
                                let _ =
                                    eval_expr(sub, &mut child, ctx, budget, depth + 1).await?;
                            }
                            owned_expr = items.into_iter().last().unwrap();
                            owned_env = Some(child);
                            continue;
                        }
                        "quote" => return Ok(items.get(1).map(sexp_to_val).unwrap_or(Val::Null)),
                        "map" => {
                            if items.len() < 3 {
                                return Err("map requires fn and list".into());
                            }
                            let func =
                                eval_expr(&items[1], cur_env, ctx, budget, depth + 1).await?;
                            let list =
                                eval_expr(&items[2], cur_env, ctx, budget, depth + 1).await?;
                            let Val::List(arr) = list else {
                                return Err("map second argument must be a list".into());
                            };
                            let mut out = Vec::with_capacity(arr.len());
                            for item in arr {
                                out.push(
                                    apply_callable(func.clone(), vec![item], ctx, budget, depth + 1)
                                        .await?,
                                );
                            }
                            return Ok(Val::List(out));
                        }
                        "filter" => {
                            if items.len() < 3 {
                                return Err("filter requires fn and list".into());
                            }
                            let func =
                                eval_expr(&items[1], cur_env, ctx, budget, depth + 1).await?;
                            let list =
                                eval_expr(&items[2], cur_env, ctx, budget, depth + 1).await?;
                            let Val::List(arr) = list else {
                                return Err("filter second argument must be a list".into());
                            };
                            let mut out = Vec::new();
                            for item in arr {
                                let keep = apply_callable(
                                    func.clone(),
                                    vec![item.clone()],
                                    ctx,
                                    budget,
                                    depth + 1,
                                )
                                .await?;
                                if keep.is_truthy() {
                                    out.push(item);
                                }
                            }
                            return Ok(Val::List(out));
                        }
                        _ => {
                            if let Some(Val::Macro {
                                params,
                                body,
                                env: mut mac_env,
                                ..
                            }) = cur_env.get(head).cloned()
                            {
                                for (i, p) in params.iter().enumerate() {
                                    let raw_arg = items.get(i + 1).map(sexp_to_val).unwrap_or(Val::Null);
                                    mac_env.insert(p.clone(), raw_arg);
                                }
                                let mut expanded = Val::Null;
                                for me in &body {
                                    expanded =
                                        eval_expr(me, &mut mac_env, ctx, budget, depth + 1).await?;
                                }
                                owned_expr = val_to_sexp(&expanded);
                                continue;
                            }

                            let mut args = Vec::with_capacity(items.len() - 1);
                            for sub in &items[1..] {
                                args.push(
                                    eval_expr(sub, cur_env, ctx, budget, depth + 1).await?,
                                );
                            }
                            if let Some(callable) = cur_env.get(head).cloned() {
                                if let Val::Lambda {
                                    name,
                                    params,
                                    mut body,
                                    env: mut clos_env,
                                } = callable
                                {
                                    if body.is_empty() {
                                        return Ok(Val::Null);
                                    }
                                    if let Some(ref fn_name) = name {
                                        clos_env.insert(
                                            fn_name.clone(),
                                            Val::Lambda {
                                                name: name.clone(),
                                                params: params.clone(),
                                                body: body.clone(),
                                                env: clos_env.clone(),
                                            },
                                        );
                                    }
                                    for (i, p) in params.iter().enumerate() {
                                        clos_env.insert(p.clone(), args.get(i).cloned().unwrap_or(Val::Null));
                                    }
                                    let last = body.pop().unwrap();
                                    for e in &body {
                                        let _ =
                                            eval_expr(e, &mut clos_env, ctx, budget, depth + 1)
                                                .await?;
                                    }
                                    owned_expr = last;
                                    owned_env = Some(clos_env);
                                    continue;
                                }
                                return apply_callable(callable, args, ctx, budget, depth + 1)
                                    .await;
                            } else {
                                return eval_builtin(head, &args, ctx).await;
                            }
                        }
                    }
                }
            }
        }
    })
}

fn eval_quasiquote<'a>(
    expr: &'a Sexp,
    env: &'a mut HashMap<String, Val>,
    ctx: &'a ScmRuntimeCtx,
    budget: &'a mut EvalBudget,
    depth: usize,
) -> Pin<Box<dyn Future<Output = Result<Val, String>> + Send + 'a>> {
    Box::pin(async move {
        if depth > DEFAULT_MAX_EVAL_DEPTH {
            return Err("scm recursion depth limit exceeded".into());
        }
        budget.tick()?;
        match expr {
            Sexp::Atom(a) => {
                if let Ok(n) = a.parse::<f64>() {
                    Ok(Val::Num(n))
                } else {
                    Ok(Val::Str(a.clone()))
                }
            }
            Sexp::Str(s) => Ok(Val::Str(s.clone())),
            Sexp::List(items) => {
                if let [Sexp::Atom(head), inner] = items.as_slice() {
                    if head == "unquote" {
                        return eval_expr(inner, env, ctx, budget, depth + 1).await;
                    }
                }
                let mut out = Vec::new();
                for item in items {
                    if let Sexp::List(sub) = item {
                        if let [Sexp::Atom(head), inner] = sub.as_slice() {
                            if head == "unquote-splicing" {
                                let spliced =
                                    eval_expr(inner, env, ctx, budget, depth + 1).await?;
                                match spliced {
                                    Val::List(l) => out.extend(l),
                                    other => out.push(other),
                                }
                                continue;
                            }
                        }
                    }
                    out.push(eval_quasiquote(item, env, ctx, budget, depth + 1).await?);
                }
                Ok(Val::List(out))
            }
        }
    })
}

fn val_to_sexp(v: &Val) -> Sexp {
    match v {
        Val::Null => Sexp::Atom("null".into()),
        Val::Bool(true) => Sexp::Atom("true".into()),
        Val::Bool(false) => Sexp::Atom("false".into()),
        Val::Num(n) => {
            if n.fract() == 0.0 {
                Sexp::Atom(format!("{}", *n as i64))
            } else {
                Sexp::Atom(n.to_string())
            }
        }
        Val::Str(s) => {
            if s.is_empty()
                || s.chars().any(|c| c.is_whitespace() || "()\";'`,\\".contains(c))
            {
                Sexp::Str(s.clone())
            } else {
                Sexp::Atom(s.clone())
            }
        }
        Val::List(l) => Sexp::List(l.iter().map(val_to_sexp).collect()),
        Val::Dict(_) | Val::Lambda { .. } | Val::Macro { .. } => Sexp::Str(v.as_str()),
    }
}

fn apply_callable<'a>(
    callable: Val,
    args: Vec<Val>,
    ctx: &'a ScmRuntimeCtx,
    budget: &'a mut EvalBudget,
    depth: usize,
) -> Pin<Box<dyn Future<Output = Result<Val, String>> + Send + 'a>> {
    Box::pin(async move {
        if depth > DEFAULT_MAX_EVAL_DEPTH {
            return Err("scm recursion depth limit exceeded".into());
        }
        budget.tick()?;
        match callable {
            Val::Lambda {
                name,
                params,
                body,
                mut env,
            } => {
                if let Some(ref fn_name) = name {
                    env.insert(
                        fn_name.clone(),
                        Val::Lambda {
                            name: name.clone(),
                            params: params.clone(),
                            body: body.clone(),
                            env: env.clone(),
                        },
                    );
                }
                for (i, p) in params.iter().enumerate() {
                    env.insert(p.clone(), args.get(i).cloned().unwrap_or(Val::Null));
                }
                let mut last = Val::Null;
                for expr in &body {
                    last = eval_expr(expr, &mut env, ctx, budget, depth + 1).await?;
                }
                Ok(last)
            }
            Val::Str(builtin_name) => eval_builtin(&builtin_name, &args, ctx).await,
            _ => Err("value is not callable".into()),
        }
    })
}

fn sexp_to_val(s: &Sexp) -> Val {
    match s {
        Sexp::Atom(a) | Sexp::Str(a) => Val::Str(a.clone()),
        Sexp::List(l) => Val::List(l.iter().map(sexp_to_val).collect()),
    }
}

