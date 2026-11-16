//! FH-21 (Freehold Ani): ActionScript in a document runs in Test Movie, as upstream runs it, because
//! it can do nothing outside the movie and a runaway script ends within its budget. This proves both.
//! The rule (Tim, 2026-11-15, as for MaterialCraft's graphs): "evaluate if no I/O, proven with a test;
//! otherwise off until turned on". If a test here fails, ActionScript must go behind a switch.
//! Written by brandkit.

use anicraft_actions::as3::ir::{Base, Function, ListenEvent, Place, Prop, Value};
use anicraft_actions::as3::run::{self, Stop, World};
use anicraft_actions::as3::{Compiled, compile};
use anicraft_actions::{Action, Property};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Every door the interpreter has to the outside is a method of `World`; this one records each
/// call by name. None of them touches a file, the network, a process or the host: they are the
/// movie's own timeline, properties, variables, trace and seeded random numbers.
#[derive(Default)]
struct Recorder {
    calls: Vec<&'static str>,
}

impl World for Recorder {
    fn act(&mut self, _: Base, _: &Action) -> Result<(), Option<String>> {
        self.calls.push("act");
        Ok(())
    }
    fn get(&mut self, _: &Place, _: Prop) -> Result<Value, String> {
        self.calls.push("get");
        Ok(Value::Num(0.0))
    }
    fn set(&mut self, _: &Place, _: Property, _: f64) -> Result<(), Option<String>> {
        self.calls.push("set");
        Ok(())
    }
    fn trace(&mut self, _: String) {
        self.calls.push("trace");
    }
    fn read(&mut self, _: &str) -> Result<Value, String> {
        self.calls.push("read");
        Ok(Value::Num(0.0))
    }
    fn write(&mut self, _: &str, _: Value) -> Result<(), String> {
        self.calls.push("write");
        Ok(())
    }
    fn function(&mut self, _: &str) -> Option<Arc<Function>> {
        self.calls.push("function");
        None
    }
    fn listen(&mut self, _: &Place, _: ListenEvent, _: &Arc<Function>, _: bool) -> Result<(), Option<String>> {
        self.calls.push("listen");
        Ok(())
    }
    fn random(&mut self) -> f64 {
        self.calls.push("random");
        0.5
    }
    fn same(&mut self, _: &Place, _: &Place) -> Result<bool, String> {
        self.calls.push("same");
        Ok(false)
    }
    fn key_code(&mut self) -> Result<f64, String> {
        self.calls.push("key_code");
        Ok(0.0)
    }
}

fn run_compiled(c: &Compiled) -> (Vec<&'static str>, Result<(), Stop>) {
    let mut w = Recorder::default();
    let (_, r) = run::run_script(&mut w, &c.body, &c.inner, run::FUEL_PER_RUN);
    (w.calls, r)
}

/// Scripts that reach for files, the network, other programs or the host. Each is refused when
/// it compiles (a problem), or compiles with the outside call left out and noted as ignored; when
/// it runs, only the movie's own calls happen.
#[test]
fn a_script_cannot_reach_files_the_network_processes_or_the_host() {
    let attempts: &[(&str, &str)] = &[
        ("file read", "var f:File = new File(\"C:/Windows/win.ini\");\nvar s:FileStream = new FileStream();\ns.open(f, FileMode.READ);\ntrace(s.readUTFBytes(10));"),
        ("file through a loader", "var l:URLLoader = new URLLoader();\nl.load(new URLRequest(\"file:///C:/Windows/win.ini\"));"),
        ("web request", "var l:URLLoader = new URLLoader();\nl.load(new URLRequest(\"https://example.com/\"));"),
        ("open a page", "navigateToURL(new URLRequest(\"https://example.com/\"), \"_blank\");"),
        ("socket", "var s:Socket = new Socket(\"127.0.0.1\", 80);\ns.writeUTFBytes(\"GET /\");"),
        ("load a movie", "var ld:Loader = new Loader();\nld.load(new URLRequest(\"evil.swf\"));"),
        ("start a program", "var p:NativeProcess = new NativeProcess();\nvar i:NativeProcessStartupInfo = new NativeProcessStartupInfo();\np.start(i);"),
        ("fscommand exec", "fscommand(\"exec\", \"calc.exe\");"),
        ("host call", "ExternalInterface.call(\"eval\", \"alert(1)\");"),
        ("quit the host", "System.exit(0);\nNativeApplication.nativeApplication.exit();"),
        ("stored data", "var so:SharedObject = SharedObject.getLocal(\"x\");\nso.data.v = 1;\nso.flush();"),
        ("clipboard", "System.setClipboard(\"x\");\nClipboard.generalClipboard.setData(ClipboardFormats.TEXT_FORMAT, \"x\");"),
        ("eval", "eval(\"trace(1)\");"),
    ];
    // Imports name nothing that runs: a script importing the file, network and desktop packages
    // compiles to its trace alone.
    let c = compile("import flash.filesystem.*;\nimport flash.net.*;\nimport flash.desktop.*;\ntrace(\"x\");").expect("imports compile");
    assert_eq!(c.body.len(), 1, "{:?}", c.body);
    assert_eq!(run_compiled(&c).0, ["trace"]);
    for (what, src) in attempts {
        match compile(src) {
            Err(problems) => assert!(!problems.is_empty(), "{what}"),
            Ok(c) => {
                // Whatever compiled runs against the movie only. The outside call is either left
                // out and noted, or taken for one of the movie's own names (`eval` is looked up as a
                // timeline function), which the movie doesn't have, so the script stops there.
                let (calls, r) = run_compiled(&c);
                let movie = ["act", "get", "set", "trace", "read", "write", "function", "listen", "random", "same", "key_code"];
                assert!(calls.iter().all(|c| movie.contains(c)), "{what}: {calls:?}");
                assert!(!c.notes.is_empty() || r.is_err(), "{what}: ran to the end with nothing noted; is the outside call running? {:?}", c.body);
            }
        }
    }
}

/// A runaway script ends within its budget, quickly, and the interpreter goes on working. Memory is
/// bounded by what the language holds: numbers, booleans and text of at most 16,384 characters in a
/// fixed set of declared variables, calls at most 16 deep; it has no arrays or objects to grow (the
/// array cases below are refused when they compile). The workspace forbids `unsafe`, so this test
/// can't count bytes with an allocator of its own; the text cases check the length limit instead.
#[test]
fn a_runaway_script_ends_within_its_budget() {
    let runaways: &[(&str, &str)] = &[
        ("endless loop", "while (true) {}"),
        ("endless for", "for (;;) { var n:int = 1; n++; }"),
        ("deep recursion", "function f(n:int):int { return f(n + 1); }\nf(0);"),
        ("text that doubles", "var s:String = \"x\";\nwhile (true) s = s + s;"),
        ("text that grows", "var s:String = \"\";\nwhile (true) s = s + \"0123456789\";"),
        ("a huge array", "var a:Array = new Array(1000000000);\ntrace(a.length);"),
        ("an array that grows", "var a:Array = [];\nwhile (true) a.push(1, 2, 3, 4, 5, 6, 7, 8);"),
        ("listeners that loop", "addEventListener(Event.ENTER_FRAME, function (e:Event):void { while (true) {} });\nwhile (true) {}"),
    ];
    for (what, src) in runaways {
        let started = Instant::now();
        let ended = match compile(src) {
            Err(p) => format!("refused at compile time: {}", p.first().map_or("", |p| p.message.as_str())),
            Ok(c) => {
                let (_, r) = run_compiled(&c);
                assert!(r.is_err(), "{what}: a runaway script finished normally");
                if what.starts_with("text") {
                    assert!(matches!(&r, Err(Stop::Error { message, .. }) if message.contains("longer than 16384")) || r == Err(Stop::Fuel), "{what}: {r:?}");
                }
                format!("{r:?}")
            }
        };
        let took = started.elapsed();
        assert!(took < Duration::from_secs(5), "{what}: ran {took:?} ({ended})");
        if what.contains("array") {
            assert!(ended.starts_with("refused"), "{what}: arrays compiled ({ended}); bound their memory before letting them run");
        }
    }
    // And the interpreter still runs an ordinary script afterwards.
    let c = compile("var n:int = 1 + 2;\ntrace(n);\nstop();").expect("an ordinary script compiles");
    let (calls, r) = run_compiled(&c);
    assert_eq!(r, Ok(()));
    assert!(calls.contains(&"trace") && calls.contains(&"act"), "{calls:?}");
}
