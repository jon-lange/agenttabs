use agenttabs::{Engine, Options, daemon};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::net::UnixStream,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const PATIENCE: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Log {
    seen: Mutex<Vec<String>>,
    changed: Condvar,
    open: Mutex<HashSet<String>>,
    opened: Condvar,
}

struct Site {
    origin: String,
    log: Arc<Log>,
}

impl Site {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(Log::default());
        let shared = log.clone();
        thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let log = shared.clone();
                thread::spawn(move || answer(conn, &log));
            }
        });
        Self { origin, log }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin)
    }

    fn count(&self, prefix: &str) -> usize {
        self.log.seen.lock().unwrap().iter().filter(|l| l.starts_with(prefix)).count()
    }

    fn arrived(&self, prefix: &str) {
        let seen = self.log.seen.lock().unwrap();
        let (_seen, late) =
            self.log.changed.wait_timeout_while(seen, PATIENCE, |s| !s.iter().any(|l| l.starts_with(prefix))).unwrap();
        let late = late.timed_out();
        drop(_seen);
        assert!(!late, "the server never saw {prefix}");
    }

    fn release_all_held_requests(&self, key: &str) {
        self.log.open.lock().unwrap().insert(format!("/hold/{key}"));
        self.log.opened.notify_all();
    }
}

fn answer(mut conn: TcpStream, log: &Log) {
    let mut input = BufReader::new(conn.try_clone().unwrap());
    let mut first = String::new();
    if input.read_line(&mut first).unwrap_or(0) == 0 {
        return;
    }
    let (mut length, mut cookie) = (0, String::new());
    loop {
        let mut header = String::new();
        if input.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
            break;
        }
        if let Some(n) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            length = n.trim().parse().unwrap_or(0);
        }
        if header.to_ascii_lowercase().starts_with("cookie:") {
            cookie = header.trim().to_owned();
        }
    }
    let _ = input.read_exact(&mut vec![0; length]);
    let mut words = first.split_whitespace();
    let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    log.seen.lock().unwrap().push(format!("{method} {target} {cookie}"));
    log.changed.notify_all();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path.starts_with("/hold/") {
        let open = log.open.lock().unwrap();
        let _open = log.opened.wait_timeout_while(open, PATIENCE, |o| !o.contains(path)).unwrap();
    }
    let (status, body) = page(path, query);
    let kind = if path.ends_with(".svg") { "image/svg+xml" } else { "text/html; charset=utf-8" };
    let _ = write!(
        conn,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

const HEAD: &str = "<!doctype html><meta charset=utf-8><body style='margin:20px;font:16px sans-serif;background:#fff'>\
<script>function hit(n){const x=new XMLHttpRequest();x.open('GET','/hit/'+n,false);x.send()}</script>";

fn page(path: &str, query: &str) -> (&'static str, String) {
    if path == "/hold/hot.js" {
        return ("200 OK", "b.onclick=()=>hit('hot')".into());
    }
    if path.ends_with(".svg") {
        let colour = if path.starts_with("/hold/") { "#00f" } else { "#f00" };
        return (
            "200 OK",
            format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='200' height='60'><rect width='200' height='60' fill='{colour}'/></svg>"
            ),
        );
    }
    let body = match path {
        "/favicon.ico" => String::new(),
        "/group" => GROUP.into(),
        "/late" => "<button>Save</button><p id=t>Toast</p><p id=result>Waiting</p>
            <script>fetch('/hold/late').then(()=>{t.remove();result.textContent='Saved'})</script>".into(),
        "/confirm" => format!("<p id=a>One</p><p id=b>Two</p><output></output><script>{}{}</script>", include_str!("../src/page.js"), CONFIRM),
        "/button" => "<button onclick=\"hit('button')\">Save</button>".into(),
        "/list" => LIST.into(),
        "/overlay" => overlay(query),
        "/jump" => REPLACE_ON_POINTER_ARRIVAL.replace("MODE", query),
        "/text" => hidden_text(query),
        "/ticker" => TICKER.into(),
        "/spa" => SPA.into(),
        "/frame" => frame(query),
        "/inner" => inner(query),
        "/slow" => "<p id=t>Loading</p><script>fetch('/hold/slow')</script>".into(),
        "/settled" => "<p id=t>Loading</p>".into(),
        "/noisy" => NOISY.into(),
        "/dialog" => DIALOG.into(),
        "/disabled" => DISABLED.replace("KEY", query),
        "/store" => STORE.replace("VALUE", query),
        "/nav" => NAV.into(),
        "/slide" => FRAME_SLIDES_UNDER_POINTER.into(),
        "/slid" => "<button style=position:fixed;inset:0 onclick=\"hit('slid')\">Frame</button>".into(),
        "/down" => down(query),
        "/field" => FIELD.into(),
        "/long" => word_after_eightieth(query),
        "/gradient" => gradient(query),
        "/redirect" => "<script>location.replace('/settled')</script>".into(),
        "/gone" => GONE.replace("MODE", query),
        "/partly" => PARTLY.into(),
        "/catcher" => "<p id=t>Payment saved</p><button id=b onclick=\"hit('catcher')\">Under</button><div style=position:fixed;inset:0></div>".into(),
        "/press" => press(query),
        "/hot" => RELOAD_WITH_HELD_HANDLER.into(),
        "/unseen" => UNSEEN.replace("KIND", query),
        "/picture" => PICTURE.replace("KIND", query),
        "/restless" => "<script>setInterval(()=>{location.href='/hold/never';fetch('/hit/restless')},20)</script>".into(),
        "/own-reload" => "<button id=b>Arm</button><script>if(!sessionStorage.again){sessionStorage.again=1;fetch('/hold/own-reload').then(()=>location.reload())}</script>".into(),
        "/mine" => format!("<h1 id=h>page {query}</h1>"),
        "/draft" => {
            format!("<form method=post action=/sent?{query}><input aria-label=Name><button>Send</button></form>")
        }
        "/landed" => "<h1>Landed</h1>".into(),
        "/pay" => format!(
            "<form method=post action='/hold/{query}'><input name=n aria-label=Name><button>Pay</button></form>"
        ),
        _ if path.starts_with("/hold/") => "<h1>Paid</h1>".into(),
        _ => String::new(),
    };
    let status = match path {
        "/broken" => "500 Internal Server Error",
        "/hold/empty" => "204 No Content",
        _ => "200 OK",
    };
    (status, format!("{HEAD}{body}"))
}

const UNSEEN: &str = "<style>#t{width:200px;height:60px;overflow:hidden}#t img{display:block;width:200px;height:60px}.hidden img{visibility:hidden}
.clear img{opacity:0}#t.zero img{width:0;height:0}.clipped img{transform:translateX(210px)}.prefix{background:url(/hold/prefix.svg)}</style>
<button id=b>Swap</button><div id=t class=KIND></div><script>if('KIND'!=='prefix')t.innerHTML='<img src=/red.svg>';
b.onclick=()=>{if('KIND'==='prefix')(window.kept=new Image()).src='/hold/pre';else t.firstChild.src='/hold/unseen.svg'}</script>";

const PICTURE: &str = "<style>#t{width:200px;height:60px}#t img{display:block}#t.old{background:url(/red.svg)}#t.new{background:url(/hold/background.svg)}
#t.mark::before{content:url(/hold/mark.svg)}</style><button id=b>Swap</button><p id=p>Saved</p><div id=t></div><p id=far style=margin-top:200px>Far</p><script>
const kind='KIND';if(kind==='image')t.innerHTML='<img src=/red.svg>';if(kind==='background')t.className='old';
b.onclick=()=>{if(kind==='image')t.firstChild.src='/hold/image.svg';if(kind==='background')t.className='new';
if(kind==='mark')t.className='mark';if(kind==='unsized')t.innerHTML='<img src=/hold/unsized.svg>';if(kind==='first')t.innerHTML='<img src=/hold/first.svg width=200 height=60>'}</script>";

const LIST: &str = "<ul id=l><li><span>alpha</span> <button>Delete</button></li><li><span>beta</span> <button>Delete</button></li></ul>
<button id=sort>Sort</button><p id=done></p><script>
l.onclick=e=>{if(e.target.localName=='button'){const row=e.target.parentNode.firstChild.textContent;hit('list/'+row);done.textContent='deleted '+row}};
sort.onclick=()=>{const[a,b]=l.querySelectorAll('span');[a.textContent,b.textContent]=[b.textContent,a.textContent]};
</script>";

fn overlay(query: &str) -> String {
    let leave = if query == "stay" { "" } else { "<script>setTimeout(()=>o.remove(),300)</script>" };
    format!(
        "<button onclick=\"hit('overlay/{query}')\">Pay</button>\
         <div id=o style='position:fixed;inset:0;background:#0008'></div>{leave}"
    )
}

const REPLACE_ON_POINTER_ARRIVAL: &str = "<style>button{position:absolute;left:20px;width:120px;height:40px}</style>
<button id=want style=top:20px>Keep</button><button id=other style=top:200px>Destroy</button><script>
want.onclick=()=>hit('jump/MODE/keep'); other.onclick=()=>hit('jump/MODE/destroy');
let left={always:1e9,once:1,never:0}['MODE'];
const swap=()=>{if(left-->0){const t=want.style.top;want.style.top=other.style.top;other.style.top=t}};
want.onmouseover=swap;
document.body.insertAdjacentHTML('beforeend',`<button autofocus style=top:300px onclick=\"hit('key/MODE')\">Key</button>`);
</script>";

fn hidden_text(query: &str) -> String {
    let (kind, broken) = query.split_once('=').unwrap_or((query, ""));
    let broken = broken == "bad";
    let style = match (kind, broken) {
        ("clip", true) => "width:200px;height:5px;overflow:hidden",
        ("clip", false) => "width:200px;height:30px;overflow:hidden",
        ("path", true) => "width:200px;clip-path:inset(0 0 100% 0)",
        ("path", false) => "width:200px;clip-path:inset(0)",
        ("color", true) => "color:#fff",
        ("color", false) => "color:#222",
        ("opacity", true) => "opacity:0",
        ("opacity", false) => "opacity:1",
        ("offscreen", true) => "position:absolute;left:-600px",
        ("offscreen", false) => "position:absolute;left:60px",
        ("ellipsis", true) => "width:60px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis",
        ("ellipsis", false) => "width:300px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis",
        _ => "",
    };
    let cover = match (kind, broken) {
        ("cover", bad) => format!(
            "<div style='position:absolute;left:0;top:{}px;width:400px;height:60px;background:#ddd;pointer-events:none'>Please sign in again to continue, your session has ended</div>",
            if bad { 0 } else { 200 }
        ),
        ("drawn_copy", bad) => format!(
            "<svg style='position:absolute;left:0;top:{}px;width:400px;height:60px'><defs><rect id=r width=400 height=60 pointer-events=none></rect></defs><use href=#r fill=#ddd style='background:#ddd'></use></svg>",
            if bad { 0 } else { 200 }
        ),
        ("own_layer", _) => {
            "<div style='position:absolute;left:0;top:0;width:400px;height:60px;z-index:1;background:#ddd'></div>"
                .into()
        }
        ("form_names", bad) => format!(
            "<form style='pointer-events:none'><input name=parentNode><input name=parentElement><input name=ownerDocument></form>\
            <div style='position:absolute;left:0;top:{}px;width:400px;height:60px;background:#ddd;pointer-events:none'></div>",
            if bad { 0 } else { 200 }
        ),
        ("component_layers", bad) => format!(
            "<div style='position:absolute;left:0;top:0;width:400px;height:60px;z-index:{};background:#fff'>Payment saved</div>",
            if bad { 5 } else { 0 }
        ),
        _ => String::new(),
    };
    let text = match (kind, broken) {
        ("own_layer", bad) => format!(
            "<b style='position:relative;z-index:{};pointer-events:none'>Payment saved</b>",
            if bad { 0 } else { 2 }
        ),
        _ => "Payment saved".into(),
    };
    if kind == "component_layers" {
        return format!(
            "<div><template shadowrootmode=open><i style='position:absolute;left:0;top:0;width:400px;height:60px;z-index:9'></i>\
            <p id=t style='position:absolute;left:0;top:0;margin:0;z-index:1'>{text}</p></template></div>{cover}"
        );
    }
    format!("<div id=t style='{style}'>{text}</div>{cover}")
}

const TICKER: &str = "<p id=clock></p><p id=t>Order placed</p><script>
let n=0;(function tick(){clock.textContent='tick '+(n++);requestAnimationFrame(tick)})();</script>";

const SPA: &str = "<div id=app><button id=go>Open settings</button></div><script>
go.onclick=()=>{hit('spa');history.pushState({},'','/spa/settings');app.innerHTML='<h1>Settings</h1>'};</script>";

fn frame(query: &str) -> String {
    let (kind, origin) = query.split_once('~').unwrap_or((query, ""));
    let wall = format!(
        "<div style='position:fixed;inset:0;background:#fd8;overflow:hidden;line-height:12px'>{}</div>",
        "session expired sign in again ".repeat(200)
    );
    let extra = match kind {
        "covered" => &wall,
        "below" | "further" => {
            "<p style='margin:0'>Unrelated words of the outer page</p><p style='margin:0'>and more of them here</p>"
        }
        _ => "",
    };
    format!(
        "<iframe src='{origin}/inner?{kind}' style='display:block;width:300px;height:80px;border:0'></iframe>{extra}"
    )
}

fn inner(kind: &str) -> String {
    let style = match kind {
        "below" => "<style>html{overflow:hidden}p{position:absolute;top:92px}</style>",
        "further" => "<style>p{position:absolute;top:300px}</style>",
        _ => "",
    };
    format!("{style}<button id=in onclick=\"hit('frame/{kind}')\">Inside</button><p id=t>Payment saved</p>")
}

const NOISY: &str =
    "<p id=t></p><script>console.error('boom-7f');fetch('/broken').then(()=>t.textContent='done')</script>";

const DIALOG: &str = "<script>alert('on load')</script><p id=t>before</p>
<button id=a onclick=\"alert('hello');t.textContent='after alert'\">Alert</button>
<button id=c onclick=\"t.textContent=confirm('sure?')?'accepted':'refused'\">Confirm</button>";

const DISABLED: &str = "<button id=b disabled onclick=\"hit('enabled/KEY')\">Send</button><p id=t>waiting</p><script>
fetch('/hold/KEY').then(()=>{b.disabled=false;t.textContent='ready'})</script>";

const STORE: &str = "<p id=t></p><script>const v='VALUE';
if(v){document.cookie='who='+v+';path=/';localStorage.who=v}
t.textContent=(document.cookie||'no cookie')+' '+(localStorage.who||'no storage')</script>";

const NAV: &str = "<a id=link href=/landed?link>Read more</a> <button id=b onclick=\"location.href='/landed?button'\">Go</button>
<p style=position:relative><a id=under href=/landed?under>Hidden link</a><span style=position:absolute;inset:0;background:#ddd></span></p>";

const RELOAD_WITH_HELD_HANDLER: &str = "<button id=b>Send</button><script>
if(sessionStorage.again){const s=document.createElement('script');s.async=true;s.src='/hold/hot.js';document.body.append(s)}
else{sessionStorage.again=1;fetch('/hold/reload').then(()=>location.reload())}</script>";

fn press(query: &str) -> String {
    let away = if query == "moves" { "this.style.marginLeft='300px'" } else { "" };
    format!("<button id=b onmousedown=\"hit('down/{query}');{away}\" onclick=\"hit('press/{query}')\">Go</button>")
}

const FRAME_SLIDES_UNDER_POINTER: &str = "<button id=b style='position:absolute;left:20px;top:20px;width:120px;height:40px' onclick=\"hit('under')\">Save</button>
<iframe id=f src=/slid style='position:absolute;left:20px;top:200px;width:200px;height:80px;border:0'></iframe>
<script>b.onmouseover=()=>f.style.top='0'</script>";

fn down(query: &str) -> String {
    let then = if query == "moves" { "this.style.marginLeft='300px'" } else { "" };
    format!(
        "<button id=b onpointerdown=\"hit('pointer/{query}');event.preventDefault();{then}\" onclick=\"hit('clicked/{query}')\">Go</button>"
    )
}

const FIELD: &str = "<input id=v value=$99 style=color:transparent><p id=p>$99</p>";

fn word_after_eightieth(query: &str) -> String {
    let style = if query == "bad" { "color:transparent" } else { "" };
    format!(
        "<article id=a style=width:900px>{}<span style='{style}'>Payment confirmed</span></article>",
        "filler ".repeat(100)
    )
}

fn gradient(query: &str) -> String {
    let style = match query {
        "bad" => "background:repeating-linear-gradient(90deg,#111 0 3px,#eee 3px 6px);color:transparent",
        _ => "background:#123;color:#fff",
    };
    format!("<h1 id=h style='width:300px;{style}'>Pay Now</h1>")
}

const GONE: &str =
    "<button onclick=this.remove()>Close</button><p class=s>one</p><p class=s>two</p><p id=h hidden>old</p>
<script>if('MODE'!='stay')setTimeout(()=>document.querySelectorAll('.s').forEach(e=>e.remove()),300)</script>";

const PARTLY: &str = "<span id=a style=overflow:hidden>Hello</span>
<div id=b>Saved <span style=visibility:hidden>spacer</span></div>
<div id=c style='contain:paint;width:20px;white-space:nowrap'>Very long text</div>";

struct Ctx {
    engine: Engine,
    site: Site,
}

fn call(engine: &Engine, request: Value) -> Value {
    engine.run(&request, &AtomicBool::new(false))
}

impl Ctx {
    fn open(&self, session: &str, path: &str, steps: Value) -> Value {
        call(&self.engine, json!({"session": session, "url": self.site.url(path), "steps": steps}))
    }
    fn then(&self, session: &str, steps: Value) -> Value {
        call(&self.engine, json!({"session": session, "steps": steps}))
    }
    fn view(&self, session: &str, path: &str) -> Value {
        let reply = call(&self.engine, json!({"session": session, "url": self.site.url(path), "view": true}));
        ok(&reply);
        reply["view"]["controls"].clone()
    }
}

#[track_caller]
fn ok(reply: &Value) {
    assert_eq!(reply["ok"], true, "{reply:#}");
}

#[track_caller]
fn fails(reply: &Value, kind: &str) {
    assert_eq!((reply["ok"].as_bool(), reply["error"]["kind"].as_str()), (Some(false), Some(kind)), "{reply:#}");
}

fn pixels(path: &Path) -> ((u32, u32), Vec<u8>) {
    let mut png = png::Decoder::new(BufReader::new(std::fs::File::open(path).unwrap())).read_info().unwrap();
    let channels = png.info().color_type.samples();
    let mut data = vec![0; png.output_buffer_size().unwrap()];
    png.next_frame(&mut data).unwrap();
    let rgb: Vec<_> = data.chunks_exact(channels).flat_map(|p| [p[0], p[1], p[2]]).collect();
    ((png.info().width, png.info().height), rgb)
}

fn click(css: &str) -> Value {
    json!({"click": {"css": css}})
}

fn expect(css: &str, text: &str) -> Value {
    json!({"expect": {"css": css}, "text": text})
}

const GROUP: &str = "<p id=a>First</p><p id=b>Second</p><p id=c style=color:transparent>Invisible</p>
<p id=d style=margin-top:1500px>Bottom</p><script>onscroll=()=>{a.remove();d.textContent='Arrived'}</script>";

const CONFIRM: &str = "
const steps=[{expect:{css:'#a'}},{expect:{css:'#b'}}];
(async()=>{
for(const el of [a,b]){
  await __at.group(steps,1000);
  if(!__at.confirmGroup().same) throw Error('unchanged');
  el.textContent+='x';
  if(__at.confirmGroup().same) throw Error('stale');
}
document.querySelector('output').textContent='confirmed'})()";

fn group_confirms_every_target(c: &Ctx) {
    let r = c.open("changes", "/confirm", json!([expect("output", "confirmed")]));
    ok(&r);
}

fn group_waits_for_first_target(c: &Ctx) {
    let opened = c.open("late", "/late", json!([expect("button", "Save")]));
    ok(&opened);
    let dir = Path::new(opened["steps"][0]["shot"].as_str().unwrap()).parent().unwrap();
    let steps = json!([
        expect("#t","Toast"),expect("button","Save"),expect("#result","Saved"),
        expect("button","Save"),expect("#result","Saved"),{"expect":{"css":"#t"},"gone":true}
    ]);
    let r = thread::scope(|s| {
        let waiting = s.spawn(|| c.then("late", steps));
        let end = Instant::now() + PATIENCE;
        while dir.read_dir().unwrap().count() == 1 && !waiting.is_finished() && Instant::now() < end {
            thread::yield_now();
        }
        c.site.release_all_held_requests("late");
        waiting.join().unwrap()
    });
    ok(&r);
    let s = &r["steps"];
    assert_eq!(s[0]["observed"], "Toast");
    assert_eq!(s[0]["shot"], s[1]["shot"]);
    assert_ne!(s[1]["shot"], s[2]["shot"]);
    assert_eq!(s[2]["observed"], "Saved");
    assert_eq!(s[2]["shot"], s[3]["shot"], "a check that had to wait shares its picture with the next");
    assert_eq!(s[3]["shot"], s[4]["shot"]);
    assert_eq!(s[5]["gone"], true);
}

fn group_evidence_and_order(c: &Ctx) {
    let a = expect("#a", "First");
    let b = json!({"expect":{"css":"#b"},"contains":true,"text":"Sec"});
    let steps = json!([&a,&b,{"read":{"css":"#a"}},&a,&b,expect("#c","Invisible"),&a]);
    let r = c.open("order", "/group", steps.clone());
    fails(&r, "not_painted");
    assert_eq!(r["error"]["step"], 5);
    assert_eq!(r["error"]["message"], "the DOM says this text is visible, but the screenshot does not show: Invisible");
    assert!(Path::new(r["error"]["shot"].as_str().unwrap()).exists());
    let done = r["steps"].as_array().unwrap();
    assert_eq!(done.len(), 5);
    for i in [0, 3] {
        assert_eq!(done[i]["checked"], "visual");
        assert_eq!(done[i + 1]["checked"], "visual");
        assert_eq!(done[i]["shot"], done[i + 1]["shot"]);
    }
    assert_ne!(done[0]["shot"], done[3]["shot"]);
    let dir = scratch();
    agenttabs::suite::save_with_evidence(&json!({"steps":steps}), &r, &dir.path().join("saved")).unwrap();
    for (i, step) in [(0, &a), (1, &b), (3, &a), (4, &b)] {
        let alone = c.then("order", json!([step]));
        ok(&alone);
        let alone = pixels(Path::new(alone["steps"][0]["shot"].as_str().unwrap()));
        assert_eq!(pixels(&dir.path().join(format!("saved.{i}.png"))), alone, "step {i} must frame its own text");
    }
}

fn group_stops_before_scroll_and_wait(c: &Ctx) {
    let steps = json!([
        expect("#a","First"),expect("#b","Second"),{"expect":{"css":"#d"}},
        expect("#d","Arrived"),{"expect":{"css":"#a"},"gone":true}
    ]);
    let r = c.open("scrolls", "/group", steps);
    ok(&r);
    let s = &r["steps"];
    assert_eq!(s[0]["shot"], s[1]["shot"]);
    assert_ne!(s[1]["shot"], s[2]["shot"]);
    assert_eq!(s[4]["gone"], true);
}

fn group_respects_evidence_modes(c: &Ctx) {
    let a = expect("#a", "First");
    let b = expect("#b", "Second");
    let dir = scratch();
    let path = dir.path().join("first.png");
    let mut golden = a.clone();
    golden["golden"] = json!(path);
    golden["update_golden"] = json!(true);
    let r = c.open("modes", "/group", json!([golden, a, b]));
    ok(&r);
    assert_eq!(r["steps"][0]["golden"], "written");
    assert_ne!(r["steps"][0]["shot"], r["steps"][1]["shot"]);
    assert_eq!(r["steps"][1]["shot"], r["steps"][2]["shot"]);
    golden["update_golden"] = json!(false);
    let replay = c.then("modes", json!([b, golden]));
    ok(&replay);
    assert_eq!(replay["steps"][1]["golden"], "same");
    let none = call(&c.engine, json!({"session":"modes","steps":[a,b],"shot":"none"}));
    ok(&none);
    for step in none["steps"].as_array().unwrap() {
        assert_eq!(step["checked"], "semantic");
        assert!(step.get("shot").is_none());
    }
    let frame = c.open("framed", "/frame?plain", json!([expect("#in", "Inside"), expect("#t", "Payment saved")]));
    ok(&frame);
    assert_ne!(frame["steps"][0]["shot"], frame["steps"][1]["shot"]);
    let shots = Path::new(r["steps"][0]["shot"].as_str().unwrap()).parent().unwrap();
    let count = || shots.read_dir().unwrap().count();
    let before = count();
    for steps in [json!([a]), json!([a, b])] {
        let pass = call(&c.engine, json!({"session":"modes","steps":steps,"shot":"failure"}));
        ok(&pass);
        for step in pass["steps"].as_array().unwrap() {
            assert_eq!(step["checked"], "visual");
            assert!(step.get("shot").is_none());
        }
        assert_eq!(count(), before);
    }
    let clipped = call(
        &c.engine,
        json!({"session":"modes","url":c.site.url("/text?clip=bad"),
        "steps":[expect("#t","Payment saved")],"shot":"failure","deadline_ms":3000}),
    );
    fails(&clipped, "clipped");
    assert!(std::fs::read(clipped["error"]["shot"].as_str().unwrap()).unwrap().starts_with(b"\x89PNG"));
}

fn missing_target(blocked: bool) -> Value {
    let dir = scratch();
    let engine = engine(dir.path());
    if blocked {
        std::fs::write(dir.path().join("shots"), []).unwrap();
    }
    let reply = call(
        &engine,
        json!({"session":"missing","url":Site::start().url("/group"),
        "steps":[expect("#absent","absent")],"deadline_ms":3000}),
    );
    fails(&reply, "not_found");
    if !blocked {
        assert!(std::fs::read(reply["shot"].as_str().unwrap()).unwrap().starts_with(b"\x89PNG"));
    }
    engine.shutdown();
    reply
}

#[test]
fn a_missing_target_returns_a_picture() {
    missing_target(false);
}

#[test]
fn a_missing_target_reports_an_unwritable_picture_folder() {
    assert!(missing_target(true)["evidence_error"].is_string());
}

fn stale_ref_after_navigation(c: &Ctx) {
    let old = c.view("nav", "/button")[0]["ref"].clone();
    let new = c.view("nav", "/button?again")[0]["ref"].clone();
    fails(&c.then("nav", json!([{"click": {"ref": old}}])), "stale_ref");
    assert_eq!(c.site.count("GET /hit/button"), 0);
    ok(&c.then("nav", json!([{"click": {"ref": new}}])));
    assert_eq!(c.site.count("GET /hit/button"), 1);
}

fn stale_ref_after_reorder(c: &Ctx) {
    let delete_alpha = c.view("sort", "/list")[0]["ref"].clone();
    ok(&c.then("sort", json!([click("#sort")])));
    fails(&c.then("sort", json!([{"click": {"ref": delete_alpha}}])), "stale_ref");
    assert_eq!(c.site.count("GET /hit/list/"), 0);
    let first_row = c.view("sort", "/list")[0]["ref"].clone();
    ok(&c.then("sort", json!([{"click": {"ref": first_row}}, expect("#done", "deleted alpha")])));
    assert_eq!((c.site.count("GET /hit/list/alpha"), c.site.count("GET /hit/list/")), (1, 1));
}

fn overlay_blocks_until_it_leaves(c: &Ctx) {
    let blocked = call(
        &c.engine,
        json!({"session": "covered", "url": c.site.url("/overlay?stay"), "steps": [click("button")], "deadline_ms": 3000}),
    );
    fails(&blocked, "occluded");
    assert_eq!(c.site.count("GET /hit/overlay/stay"), 0);
    ok(&c.open("uncovered", "/overlay?leave", json!([click("button")])));
    assert_eq!(c.site.count("GET /hit/overlay/leave"), 1);
}

fn a_jumping_button_never_clicks_its_neighbour(c: &Ctx) {
    let steps = json!([click("#want")]);
    let request =
        json!({"session": "jump-always", "url": c.site.url("/jump?always"), "steps": steps, "deadline_ms": 3000});
    fails(&call(&c.engine, request), "intercepted");
    ok(&c.open("jump-once", "/jump?once", steps.clone()));
    ok(&c.open("jump-never", "/jump?never", steps));
    assert_eq!(c.site.count("GET /hit/jump/always/"), 0);
    assert_eq!(c.site.count("GET /hit/jump/once/keep"), 1);
    assert_eq!(c.site.count("GET /hit/jump/never/keep"), 1);
    assert!(!c.site.log.seen.lock().unwrap().iter().any(|l| l.ends_with("/destroy")));
}

fn unreadable_text_is_reported(c: &Ctx) {
    let kinds = [
        ("clip", "clipped"),
        ("path", "not_painted"),
        ("color", "not_painted"),
        ("opacity", "hidden"),
        ("cover", "covered"),
        ("drawn_copy", "covered"),
        ("own_layer", "covered"),
        ("form_names", "covered"),
        ("component_layers", "covered"),
        ("offscreen", "not_painted"),
        ("ellipsis", "clipped"),
    ];
    thread::scope(|s| {
        for (kind, error) in kinds {
            s.spawn(move || {
                let steps = json!([expect("#t", "Payment saved")]);
                let bad = json!({"session": format!("{kind}-bad"), "url": c.site.url(&format!("/text?{kind}=bad")),
                    "steps": steps, "deadline_ms": 2500});
                fails(&call(&c.engine, bad), error);
                ok(&c.open(&format!("{kind}-good"), &format!("/text?{kind}=good"), steps));
            });
        }
    });
}

fn a_busy_neighbour_does_not_disturb_a_check(c: &Ctx) {
    ok(&c.open("ticker", "/ticker", json!([expect("#t", "Order placed")])));
    let wrong = json!({"session": "ticker", "steps": [expect("#t", "Order failed")], "deadline_ms": 600});
    fails(&call(&c.engine, wrong), "text_mismatch");
}

fn push_state_replaces_the_controls(c: &Ctx) {
    let go = c.view("spa", "/spa")[0]["ref"].clone();
    ok(&c.then("spa", json!([{"click": {"ref": go}}, expect("h1", "Settings")])));
    fails(&c.then("spa", json!([{"click": {"ref": go}}])), "stale_ref");
    assert_eq!(c.site.count("GET /hit/spa"), 1);
}

fn same_origin_frames_are_read_and_clicked(c: &Ctx) {
    ok(&c.open("frame", "/frame?plain", json!([click("#in"), expect("#t", "Payment saved")])));
    assert_eq!(c.site.count("GET /hit/frame/plain"), 1);
}

fn a_frame_under_a_parent_overlay_is_reported(c: &Ctx) {
    let steps = json!([click("#in")]);
    let request = json!({"session": "fc", "url": c.site.url("/frame?covered"), "steps": steps, "deadline_ms": 3000});
    fails(&call(&c.engine, request), "intercepted");
    assert_eq!(c.site.count("GET /hit/frame/covered"), 0);
    fails(&c.then("fc", json!([expect("#t", "Payment saved")])), "covered");
}

fn text_outside_a_frame_is_not_vouched_for(c: &Ctx) {
    let reply = c.open("fb", "/frame?below", json!([expect("#t", "Payment saved")]));
    fails(&reply, "clipped");
}

fn text_further_down_a_frame_is_scrolled_to(c: &Ctx) {
    ok(&c.open("fs", "/frame?further", json!([expect("#t", "Payment saved")])));
}

fn a_cross_origin_frame_is_named(c: &Ctx) {
    let other = Site::start();
    let request = json!({"session": "xo", "url": c.site.url(&format!("/frame?plain~{}", other.origin)),
        "steps": [expect("#t", "Payment saved")], "deadline_ms": 3000});
    let reply = call(&c.engine, request);
    fails(&reply, "not_found");
    assert_eq!(reply["error"]["cross_origin_frames"], 1, "{reply:#}");
    assert_eq!(reply["view"]["cross_origin_frames"], 1, "{reply:#}");
    ok(&c.open("so", &format!("/frame?plain~{}", c.site.origin), json!([expect("#t", "Payment saved")])));
}

fn loading_is_told_from_wrong(c: &Ctx) {
    for (session, path, loading) in [("slow", "/slow", true), ("settled", "/settled", false)] {
        let request =
            json!({"session": session, "url": c.site.url(path), "steps": [expect("#t", "Ready")], "deadline_ms": 3000});
        let reply = call(&c.engine, request);
        fails(&reply, "text_mismatch");
        assert_eq!(reply["error"]["loading"], loading, "{reply:#}");
    }
    c.site.release_all_held_requests("slow");
}

fn page_errors_are_reported(c: &Ctx) {
    let noisy = c.open("noisy", "/noisy", json!([expect("#t", "done")]));
    ok(&noisy);
    let problems = noisy["problems"].to_string();
    assert!(
        problems.contains("boom-7f") && problems.contains("HTTP 500") && problems.contains("/broken"),
        "{problems}"
    );
    let quiet = c.open("quiet", "/settled", json!([expect("#t", "Loading")]));
    ok(&quiet);
    assert!(quiet.get("problems").is_none(), "{quiet:#}");
}

fn dialogs_do_not_hang(c: &Ctx) {
    let steps = json!([click("#a"), expect("#t", "after alert"), click("#c"), expect("#t", "refused")]);
    let reply = c.open("dialog", "/dialog", steps);
    ok(&reply);
    let problems = reply["problems"].to_string();
    assert!(problems.contains("on load") && problems.contains("hello") && problems.contains("sure?"), "{problems}");
}

fn a_cancelled_click_never_happens(c: &Ctx) {
    let cancel = AtomicBool::new(false);
    let request = json!({"session": "cancel", "url": c.site.url("/disabled?cancel"), "steps": [click("#b")]});
    let (reply, took) = thread::scope(|s| {
        let run = s.spawn(|| c.engine.run(&request, &cancel));
        c.site.arrived("GET /hold/cancel");
        cancel.store(true, Ordering::Relaxed);
        let start = Instant::now();
        (run.join().unwrap(), start.elapsed())
    });
    fails(&reply, "cancelled");
    assert!(took < Duration::from_secs(2), "{took:?}");
    c.site.release_all_held_requests("cancel");
    ok(&c.then("cancel", json!([expect("#t", "ready")])));
    assert_eq!(c.site.count("GET /hit/enabled/cancel"), 0);
    ok(&c.then("cancel", json!([click("#b")])));
    assert_eq!(c.site.count("GET /hit/enabled/cancel"), 1);
}

fn sessions_share_no_storage(c: &Ctx) {
    ok(&c.open("alice", "/store?alice", json!([expect("#t", "who=alice alice")])));
    ok(&c.open("bob", "/store", json!([expect("#t", "no cookie no storage")])));
    ok(&c.open("bob", "/store?bob", json!([expect("#t", "who=bob bob")])));
    ok(&c.open("alice", "/store", json!([expect("#t", "who=alice alice")])));
    let seen = c.site.log.seen.lock().unwrap().clone();
    let cookies: Vec<_> = seen.iter().filter(|l| l.starts_with("GET /store") && l.contains("who=")).collect();
    assert_eq!(cookies.len(), 1, "{cookies:?}");
    assert!(cookies[0].ends_with("who=alice"), "{cookies:?}");
}

fn a_click_that_navigates_is_ok(c: &Ctx) {
    for (session, css, seen) in [("by-link", "#link", "GET /landed?link"), ("by-script", "#b", "GET /landed?button")] {
        ok(&c.open(session, "/nav", json!([click(css), expect("h1", "Landed")])));
        assert_eq!(c.site.count(seen), 1);
    }
    let request =
        json!({"session": "under", "url": c.site.url("/nav"), "steps": [click("#under")], "deadline_ms": 3000});
    fails(&call(&c.engine, request), "occluded");
    assert_eq!(c.site.count("GET /landed?under"), 0);
}

fn a_form_is_submitted_once(c: &Ctx) {
    let slow = json!({"session": "pay-slow", "url": c.site.url("/pay?pay-slow"),
        "steps": [click("button"), expect("h1", "Paid")], "deadline_ms": 3000});
    let reply = call(&c.engine, slow);
    assert_eq!(reply["ok"], false, "{reply:#}");
    assert_eq!(c.site.count("POST /hold/pay-slow"), 1);
    c.site.release_all_held_requests("pay-slow");
    ok(&c.then("pay-slow", json!([expect("h1", "Paid")])));
    assert_eq!(c.site.count("POST /hold/pay-slow"), 1);
    c.site.release_all_held_requests("pay-enter");
    let enter = json!([{"fill": {"label": "Name"}, "value": "Ada"}, {"press": "Enter"}, expect("h1", "Paid")]);
    ok(&c.open("pay-enter", "/pay?pay-enter", enter));
    assert_eq!(c.site.count("POST /hold/pay-enter"), 1);
}

fn a_lost_renderer_or_browser_is_local(c: &Ctx) {
    let own = Own::new();
    let open = |session: &str| {
        let steps = json!([expect("#t", "Loading")]);
        call(&own.engine, json!({"session": session, "url": c.site.url("/settled"), "steps": steps}))
    };
    let again = |session: &str| call(&own.engine, json!({"session": session, "steps": [expect("#t", "Loading")]}));
    ok(&open("first"));
    let browser = own.engine.status()["browser_pid"].as_u64().unwrap();
    let before = renderers(browser);
    ok(&open("second"));
    let added: Vec<_> = renderers(browser).into_iter().filter(|p| !before.contains(p)).collect();
    assert_eq!(added.len(), 1, "expected one new renderer, got {added:?} after {before:?}");
    kill(added[0]);
    fails(&again("second"), "page_crashed");
    ok(&again("first"));
    let back = open("second");
    ok(&back);
    let held = json!({"session": "first", "url": c.site.url("/disabled?kill"), "steps": [click("#b")]});
    thread::scope(|s| {
        let run = s.spawn(|| call(&own.engine, held));
        c.site.arrived("GET /hold/kill");
        kill(browser);
        fails(&run.join().unwrap(), "browser_crashed");
    });
    c.site.release_all_held_requests("kill");
    fails(&again("first"), "browser_crashed");
    ok(&open("first"));
    ok(&open("second"));
    own.engine.shutdown();
}

struct Own {
    engine: Engine,
    _dir: tempfile::TempDir,
}

impl Own {
    fn new() -> Self {
        let dir = scratch();
        Self { engine: engine(dir.path()), _dir: dir }
    }
}

fn kill(pid: u64) {
    assert!(Command::new("kill").args(["-9", &pid.to_string()]).status().unwrap().success());
}

fn renderers(browser: u64) -> Vec<u64> {
    let out = Command::new("ps").args(["-Ao", "pid=,ppid=,command="]).output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains("--type=renderer") && l.split_whitespace().nth(1) == Some(&browser.to_string()))
        .filter_map(|l| l.split_whitespace().next()?.parse().ok())
        .collect()
}

fn a_click_waits_for_the_reloaded_page(c: &Ctx) {
    ok(&c.open("hot", "/hot", json!([])));
    c.site.release_all_held_requests("reload");
    c.site.arrived("GET /hold/hot.js");
    let early = call(&c.engine, json!({"session": "hot", "steps": [click("#b")], "deadline_ms": 600}));
    fails(&early, "still_loading");
    let reply = thread::scope(|s| {
        let run = s.spawn(|| c.then("hot", json!([click("#b")])));
        while !busy(&c.engine, "hot") {
            thread::yield_now();
        }
        c.site.release_all_held_requests("hot.js");
        run.join().unwrap()
    });
    ok(&reply);
    assert_eq!(c.site.count("GET /hit/hot"), 1);
}

fn opening_wins_over_a_reload_the_page_starts_itself(c: &Ctx) {
    ok(&c.open("own-reload", "/own-reload", json!([click("#b")])));
    let reply = thread::scope(|s| {
        let run = s.spawn(|| c.open("own-reload", "/hold/next", json!([{"expect": {"css": "h1"}, "text": "Paid"}])));
        c.site.arrived("GET /hold/next");
        c.site.release_all_held_requests("own-reload");
        while c.site.count("GET /hold/next") < 2 && !run.is_finished() {
            thread::yield_now();
        }
        c.site.release_all_held_requests("next");
        run.join().unwrap()
    });
    ok(&reply);
    assert_eq!(reply["url"], c.site.url("/hold/next"));
    ok(&c.open("own-reload", "/restless", json!([])));
    let answered = json!({"session": "own-reload", "url": c.site.url("/hold/empty"), "deadline_ms": 2000});
    let reply = thread::scope(|s| {
        let run = s.spawn(|| call(&c.engine, answered));
        c.site.arrived("GET /hold/empty");
        let tried = c.site.count("GET /hit/restless");
        while c.site.count("GET /hit/restless") < tried + 2 && !run.is_finished() {
            thread::yield_now();
        }
        c.site.release_all_held_requests("empty");
        run.join().unwrap()
    });
    fails(&reply, "navigation");
    assert_eq!(c.site.count("GET /hold/empty"), 1);
}

fn a_picture_never_shows_an_image_that_is_still_loading(c: &Ctx) {
    let box_only = json!({"expect": {"css": "#t"}});
    for kind in ["image", "background", "mark", "first", "unsized"] {
        let held = format!("/hold/{kind}.svg");
        ok(&c.open(kind, &format!("/picture?{kind}"), json!([click("#b")])));
        c.site.arrived(&format!("GET {held}"));
        ok(&c.then(kind, json!([{"expect": {"css": "#far"}, "text": "Far"}])));
        for steps in [json!([box_only]), json!([{"expect": {"css": "#p"}, "text": "Saved"}, box_only])] {
            let reply = call(&c.engine, json!({"session": kind, "steps": steps, "deadline_ms": 700}));
            fails(&reply, "image_loading");
            assert_eq!(reply["error"]["waiting_for"], json!([c.site.url(&held)]), "{kind}");
        }
        let reply = thread::scope(|s| {
            let run = s.spawn(|| c.then(kind, json!([box_only])));
            c.site.release_all_held_requests(&format!("{kind}.svg"));
            run.join().unwrap()
        });
        ok(&reply);
        let ((width, height), rgb) = pixels(Path::new(reply["steps"][0]["shot"].as_str().unwrap()));
        let middle = 3 * (height / 2 * width + width / 2) as usize;
        assert_eq!(rgb[middle..middle + 3], [0, 0, 255], "{kind}");
    }
}

fn a_loading_image_nobody_can_see_does_not_hold_a_check(c: &Ctx) {
    c.site.release_all_held_requests("prefix.svg");
    for kind in ["hidden", "clear", "zero", "clipped", "prefix"] {
        ok(&c.open("unseen", &format!("/unseen?{kind}"), json!([click("#b")])));
        c.site.arrived(if kind == "prefix" { "GET /hold/pre " } else { "GET /hold/unseen.svg" });
        let steps = json!([{"expect": {"css": "#t"}}]);
        let reply = call(&c.engine, json!({"session": "unseen", "steps": steps, "deadline_ms": 700}));
        assert_eq!(reply["ok"], true, "{kind} {reply:#}");
    }
    c.site.release_all_held_requests("unseen.svg");
    c.site.release_all_held_requests("pre");
}

fn busy(engine: &Engine, session: &str) -> bool {
    let status = engine.status();
    status["sessions"].as_array().unwrap().iter().any(|s| s["session"] == session && s["busy"] == true)
}

fn a_lost_page_does_nothing_until_it_is_opened_again(c: &Ctx) {
    type Lose = fn(&Engine);
    let ways: [(&str, Lose); 2] =
        [("page_released", |e| e.park(Duration::ZERO)), ("session_expired", |e| e.sweep(Duration::ZERO))];
    for (kind, lose) in ways {
        let own = Own::new();
        let run = |url: Option<&str>, steps: Value, deadline: u64| {
            let mut request = json!({"session": "draft", "steps": steps, "deadline_ms": deadline});
            if let Some(url) = url {
                request["url"] = json!(url);
            }
            call(&own.engine, request)
        };
        let address = c.site.url(&format!("/draft?{kind}"));
        ok(&run(Some(&address), json!([]), 10000));
        lose(&own.engine);
        for steps in [json!([click("button")]), json!([{"read": {"css": "button"}}]), json!([])] {
            fails(&run(None, steps, 10000), kind);
        }
        let interrupted = run(Some(&c.site.url(&format!("/hold/{kind}"))), json!([]), 300);
        assert_eq!((&interrupted["ok"], &interrupted["recovered_from"]), (&json!(false), &json!(kind)));
        fails(&run(None, json!([]), 10000), kind);
        c.site.release_all_held_requests(kind);
        fails(&run(None, json!([click("button")]), 10000), kind);
        assert_eq!(c.site.count(&format!("POST /sent?{kind}")), 0);
        let opened = run(Some(&address), json!([{"read": {"css": "button"}}]), 10000);
        ok(&opened);
        assert_eq!(opened["recovered_from"], kind, "{opened:#}");
        let next = run(None, json!([click("button")]), 10000);
        ok(&next);
        assert!(next.get("recovered_from").is_none(), "{next:#}");
        c.site.arrived(&format!("POST /sent?{kind}"));
        own.engine.shutdown();
    }
}

fn a_claimed_session_never_expires_under_its_client(c: &Ctx) {
    let own = Own::new();
    assert!(own.engine.claim("mine"));
    ok(&call(&own.engine, json!({"session": "mine", "url": c.site.url("/settled"), "ephemeral": true})));
    own.engine.sweep(Duration::ZERO);
    assert!(!own.engine.claim("mine"), "another client could take the name");
    ok(&call(&own.engine, json!({"session": "mine", "ephemeral": true, "steps": [{"read": {"css": "#t"}}]})));
    own.engine.shutdown();
}

fn many_sessions_each_keep_their_own_page(c: &Ctx) {
    let own = Own::new();
    let round = |open: bool| {
        thread::scope(|s| {
            for n in 0..48 {
                let (own, site) = (&own, &c.site);
                s.spawn(move || {
                    let url = site.url(&format!("/mine?{n}"));
                    let text = format!("page {n}");
                    let mut request = json!({"session": format!("s{n}"), "deadline_ms": 25000,
                        "steps": [{"read": {"css": "#h"}}, expect("#h", &text)]});
                    if open {
                        request["url"] = json!(url);
                    }
                    let reply = call(&own.engine, request);
                    ok(&reply);
                    assert_eq!(reply["url"], url, "{reply:#}");
                    assert_eq!(reply["steps"][0]["read"], text, "{reply:#}");
                    assert_eq!(reply["steps"][1]["observed"], text, "{reply:#}");
                });
            }
        });
    };
    round(true);
    round(false);
    own.engine.park(Duration::ZERO);
    round(true);
    own.engine.shutdown();
}

fn a_transparent_click_catcher_hides_nothing(c: &Ctx) {
    ok(&c.open("catcher", "/catcher", json!([expect("#t", "Payment saved")])));
    let request = json!({"session": "catcher", "steps": [click("#b")], "deadline_ms": 600});
    fails(&call(&c.engine, request), "occluded");
    assert_eq!(c.site.count("GET /hit/catcher"), 0);
}

fn a_click_is_only_ok_when_the_click_arrives(c: &Ctx) {
    fails(&c.open("moves", "/press?moves", json!([click("#b")])), "click_incomplete");
    assert_eq!((c.site.count("GET /hit/down/moves"), c.site.count("GET /hit/press/moves")), (1, 0));
    ok(&c.open("stays", "/press?stays", json!([click("#b")])));
    assert_eq!((c.site.count("GET /hit/down/stays"), c.site.count("GET /hit/press/stays")), (1, 1));
}

fn quick(c: &Ctx, session: &str, path: Option<&str>, steps: Value) -> Value {
    let mut request = json!({"session": session, "steps": steps, "deadline_ms": 3000});
    if let Some(path) = path {
        request["url"] = json!(c.site.url(path));
    }
    call(&c.engine, request)
}

fn a_frame_sliding_under_the_pointer_gets_no_click(c: &Ctx) {
    let reply = quick(c, "slide", Some("/slide"), json!([click("#b")]));
    assert_eq!(reply["ok"], false, "{reply:#}");
    assert_eq!((c.site.count("GET /hit/slid"), c.site.count("GET /hit/under")), (0, 0));
}

fn a_press_is_never_repeated(c: &Ctx) {
    ok(&quick(c, "pd-stays", Some("/down?stays"), json!([click("#b")])));
    fails(&quick(c, "pd-moves", Some("/down?moves"), json!([click("#b")])), "click_incomplete");
    for (seen, times) in [("pointer/stays", 1), ("clicked/stays", 1), ("pointer/moves", 1), ("clicked/moves", 0)] {
        assert_eq!(c.site.count(&format!("GET /hit/{seen}")), times, "{seen}");
    }
}

fn a_blocked_click_does_not_swallow_the_next_key(c: &Ctx) {
    fails(&quick(c, "key", Some("/jump?always"), json!([click("#want")])), "intercepted");
    ok(&quick(c, "key", None, json!([{"press": "Enter"}])));
    assert_eq!(c.site.count("GET /hit/key/always"), 1);
}

fn visual_is_claimed_only_for_pixels_looked_at(c: &Ctx) {
    let field = quick(c, "field", Some("/field"), json!([expect("#v", "$99"), expect("#p", "$99")]));
    ok(&field);
    assert_eq!(field["steps"][0]["checked"], "semantic", "{field:#}");
    assert!(field["steps"][0]["why"].is_string(), "{field:#}");
    assert_eq!(field["steps"][1]["checked"], "visual", "{field:#}");
    let has = json!([{"expect": {"css": "#a"}, "text": "Payment confirmed", "contains": true}]);
    fails(&quick(c, "long-bad", Some("/long?bad"), has.clone()), "not_painted");
    let long = quick(c, "long-good", Some("/long?good"), has);
    ok(&long);
    assert_eq!(long["steps"][0]["checked"], "visual", "{long:#}");
}

fn a_busy_background_is_not_called_visual(c: &Ctx) {
    for (query, checked) in [("bad", "semantic"), ("good", "visual")] {
        let reply = quick(c, query, Some(&format!("/gradient?{query}")), json!([expect("#h", "Pay Now")]));
        ok(&reply);
        assert_eq!(reply["steps"][0]["checked"], checked, "{reply:#}");
    }
}

fn a_first_call_cut_short_does_not_poison_the_session(c: &Ctx) {
    thread::scope(|s| {
        for ms in [1, 4, 8, 12, 16, 24] {
            s.spawn(move || {
                let session = format!("short{ms}");
                call(&c.engine, json!({"session": session, "url": c.site.url("/settled"), "deadline_ms": ms}));
                let request = json!({"session": session, "url": c.site.url("/settled"), "deadline_ms": 4000,
                    "steps": [expect("#t", "Loading")]});
                ok(&call(&c.engine, request));
            });
        }
    });
}

fn a_redirect_by_script_is_followed(c: &Ctx) {
    ok(&quick(c, "redirect", Some("/redirect"), json!([expect("#t", "Loading")])));
}

fn gone_means_no_longer_shown(c: &Ctx) {
    let close = c.view("gone", "/gone?leave")[0]["ref"].clone();
    let gone = |css: &str| json!({"expect": {"css": css}, "gone": true});
    let steps = json!([gone(".s"), {"click": {"ref": close}}, {"expect": {"ref": close}, "gone": true},
        {"expect": {"css": "#h"}, "gone": true, "text": "new"}]);
    ok(&quick(c, "gone", None, steps));
    fails(&quick(c, "stays", Some("/gone?stay"), json!([gone(".s")])), "still_present");
}

fn readable_text_passes_and_contained_text_does_not(c: &Ctx) {
    ok(&quick(c, "partly", Some("/partly"), json!([expect("#a", "Hello"), expect("#b", "Saved")])));
    fails(&quick(c, "partly", None, json!([expect("#c", "Very long text")])), "clipped");
}

fn reading_nothing_is_not_ok(c: &Ctx) {
    ok(&quick(c, "read", Some("/settled"), json!([{"read": {"css": "#t"}}])));
    fails(&quick(c, "read", None, json!([{"read": {"css": "#price-typo"}}])), "not_found");
}

struct Daemon {
    child: Child,
    dir: tempfile::TempDir,
}

impl Daemon {
    fn start() -> Self {
        let dir = scratch();
        let child = Command::new(env!("CARGO_BIN_EXE_agenttabs"))
            .arg("daemon")
            .env("AGENTTABS_DIR", dir.path())
            .env("AGENTTABS_BROWSER", daemon::find_browser().unwrap())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self { child, dir }
    }

    fn connect(&self) -> UnixStream {
        let end = Instant::now() + PATIENCE;
        loop {
            match UnixStream::connect(self.dir.path().join("run.sock")) {
                Ok(c) => return c,
                Err(e) => assert!(Instant::now() < end, "no daemon: {e}"),
            }
            thread::yield_now();
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = daemon::ask(&self.connect(), &json!({"op": "stop"}));
        let _ = self.child.wait();
    }
}

fn sessions(conn: &UnixStream) -> Vec<String> {
    let status = daemon::ask(conn, &json!({"op": "status"})).unwrap();
    let mut names: Vec<_> =
        status["sessions"].as_array().unwrap().iter().map(|s| s["session"].as_str().unwrap().to_owned()).collect();
    names.sort();
    names
}

fn a_client_that_leaves_takes_only_its_ephemeral_sessions(c: &Ctx) {
    let daemon = Daemon::start();
    let watcher = daemon.connect();
    let leaver = daemon.connect();
    for (session, ephemeral) in [("temp", true), ("kept", false)] {
        let request = json!({"id": session, "session": session, "ephemeral": ephemeral, "url": c.site.url("/settled")});
        ok(&daemon::ask(&leaver, &request).unwrap());
    }
    let pending = json!({"id": 3, "session": "waiting", "ephemeral": true, "url": c.site.url("/disabled?leave"),
        "steps": [click("#b")], "deadline_ms": 60000});
    writeln!(&leaver, "{pending}").unwrap();
    c.site.arrived("GET /hold/leave");
    let repeated = daemon::ask(&leaver, &pending).unwrap();
    fails(&repeated, "busy");
    assert_eq!(sessions(&watcher), ["kept", "temp", "waiting"]);
    drop(leaver);
    let end = Instant::now() + PATIENCE;
    while sessions(&watcher) != ["kept"] {
        assert!(Instant::now() < end, "still open: {:?}", sessions(&watcher));
        thread::yield_now();
    }
    c.site.release_all_held_requests("leave");
    assert_eq!(c.site.count("GET /hit/enabled/leave"), 0);
}

type Case = (&'static str, fn(&Ctx));

const CASES: &[Case] = &[
    ("group_respects_evidence_modes", group_respects_evidence_modes),
    ("group_waits_for_first_target", group_waits_for_first_target),
    ("group_confirms_every_target", group_confirms_every_target),
    ("group_evidence_and_order", group_evidence_and_order),
    ("group_stops_before_scroll_and_wait", group_stops_before_scroll_and_wait),
    ("stale_ref_after_navigation", stale_ref_after_navigation),
    ("stale_ref_after_reorder", stale_ref_after_reorder),
    ("overlay_blocks_until_it_leaves", overlay_blocks_until_it_leaves),
    ("a_jumping_button_never_clicks_its_neighbour", a_jumping_button_never_clicks_its_neighbour),
    ("unreadable_text_is_reported", unreadable_text_is_reported),
    ("a_busy_neighbour_does_not_disturb_a_check", a_busy_neighbour_does_not_disturb_a_check),
    ("push_state_replaces_the_controls", push_state_replaces_the_controls),
    ("same_origin_frames_are_read_and_clicked", same_origin_frames_are_read_and_clicked),
    ("a_frame_under_a_parent_overlay_is_reported", a_frame_under_a_parent_overlay_is_reported),
    ("text_outside_a_frame_is_not_vouched_for", text_outside_a_frame_is_not_vouched_for),
    ("text_further_down_a_frame_is_scrolled_to", text_further_down_a_frame_is_scrolled_to),
    ("a_cross_origin_frame_is_named", a_cross_origin_frame_is_named),
    ("loading_is_told_from_wrong", loading_is_told_from_wrong),
    ("page_errors_are_reported", page_errors_are_reported),
    ("dialogs_do_not_hang", dialogs_do_not_hang),
    ("a_cancelled_click_never_happens", a_cancelled_click_never_happens),
    ("sessions_share_no_storage", sessions_share_no_storage),
    ("a_click_that_navigates_is_ok", a_click_that_navigates_is_ok),
    ("a_form_is_submitted_once", a_form_is_submitted_once),
    ("a_lost_renderer_or_browser_is_local", a_lost_renderer_or_browser_is_local),
    ("a_client_that_leaves_takes_only_its_ephemeral_sessions", a_client_that_leaves_takes_only_its_ephemeral_sessions),
    ("a_click_waits_for_the_reloaded_page", a_click_waits_for_the_reloaded_page),
    ("opening_wins_over_a_reload_the_page_starts_itself", opening_wins_over_a_reload_the_page_starts_itself),
    ("a_picture_never_shows_an_image_that_is_still_loading", a_picture_never_shows_an_image_that_is_still_loading),
    ("a_loading_image_nobody_can_see_does_not_hold_a_check", a_loading_image_nobody_can_see_does_not_hold_a_check),
    ("a_lost_page_does_nothing_until_it_is_opened_again", a_lost_page_does_nothing_until_it_is_opened_again),
    ("a_claimed_session_never_expires_under_its_client", a_claimed_session_never_expires_under_its_client),
    ("many_sessions_each_keep_their_own_page", many_sessions_each_keep_their_own_page),
    ("a_transparent_click_catcher_hides_nothing", a_transparent_click_catcher_hides_nothing),
    ("a_click_is_only_ok_when_the_click_arrives", a_click_is_only_ok_when_the_click_arrives),
    ("a_frame_sliding_under_the_pointer_gets_no_click", a_frame_sliding_under_the_pointer_gets_no_click),
    ("a_press_is_never_repeated", a_press_is_never_repeated),
    ("a_blocked_click_does_not_swallow_the_next_key", a_blocked_click_does_not_swallow_the_next_key),
    ("visual_is_claimed_only_for_pixels_looked_at", visual_is_claimed_only_for_pixels_looked_at),
    ("a_busy_background_is_not_called_visual", a_busy_background_is_not_called_visual),
    ("a_first_call_cut_short_does_not_poison_the_session", a_first_call_cut_short_does_not_poison_the_session),
    ("a_redirect_by_script_is_followed", a_redirect_by_script_is_followed),
    ("gone_means_no_longer_shown", gone_means_no_longer_shown),
    ("readable_text_passes_and_contained_text_does_not", readable_text_passes_and_contained_text_does_not),
    ("reading_nothing_is_not_ok", reading_nothing_is_not_ok),
];

fn scratch() -> tempfile::TempDir {
    tempfile::Builder::new().prefix("at-adv").tempdir_in("/tmp").unwrap()
}

fn engine(dir: &Path) -> Engine {
    Engine::new(Options { browser: daemon::find_browser().unwrap(), dir: dir.into(), active: 32 })
}

#[test]
fn a_first_call_cut_short_while_the_browser_starts_does_not_poison_the_session() {
    let dir = scratch();
    let ctx = Ctx { engine: engine(dir.path()), site: Site::start() };
    a_first_call_cut_short_does_not_poison_the_session(&ctx);
    ctx.engine.shutdown();
}

#[test]
fn adversarial() {
    let dir = scratch();
    let ctx = Ctx { engine: engine(dir.path()), site: Site::start() };
    let only = std::env::var("ADVERSARIAL").unwrap_or_default();
    let next = Mutex::new(CASES.iter().filter(|(name, _)| name.contains(&only)));
    let failed = Mutex::new(Vec::new());
    thread::scope(|s| {
        for _ in 0..thread::available_parallelism().unwrap().get() {
            s.spawn(|| {
                loop {
                    let Some((name, case)) = next.lock().unwrap().next() else { break };
                    let start = Instant::now();
                    if catch_unwind(AssertUnwindSafe(|| case(&ctx))).is_err() {
                        failed.lock().unwrap().push(*name);
                    }
                    eprintln!("{name}: {:?}", start.elapsed());
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    ctx.engine.shutdown();
    assert!(failed.is_empty(), "failed cases: {failed:?}");
}
