//! A scriptable [`Host`] for tests.
//!
//! [`FakeMux`] is compiled into the library, not just this crate's tests, so
//! every crate that needs to drive a scheduler, planner or tick against a
//! multiplexer can use the same double. It does no I/O at all: ids are
//! deterministic, every call is recorded in order, and screen text, agent state
//! and events are whatever the test scripted.
//!
//! It is also where a host's *lacks* are written down: [`Capabilities::all`]
//! minus whatever a builder took away, with every removed capability's verb
//! answering [`MuxError::Unsupported`] naming it. A caller's degraded path is
//! therefore testable without a host that really is old.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use crate::types::{
    AgentState, Capabilities, Direction, Key, MuxError, MuxEvent, Outcome, PaneId, Tab, TabId,
    Waited, Workspace, WorkspaceId,
};
use crate::{AgentLaunch, AgentRole, Host, LiveAgent, Result};

/// One call the fake recorded, in the order it was made.
///
/// Argument order matches the trait method, except that calls carrying no
/// interesting data keep only the fields a test would assert on.
#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    /// `capabilities()`.
    Capabilities,
    /// `find_space(name)`.
    FindSpace(String),
    /// `list_spaces()`.
    ListSpaces,
    /// `ensure_space(name, cwd)`.
    EnsureSpace(String, PathBuf),
    /// `create_space(name, cwd)`.
    CreateSpace(String, PathBuf),
    /// `close_space(space)`.
    CloseSpace(WorkspaceId),
    /// `focus_space(space)`.
    FocusSpace(WorkspaceId),
    /// `list_tabs(space)`.
    ListTabs(WorkspaceId),
    /// `rename_tab(tab, title)`.
    RenameTab(TabId, String),
    /// `focus_tab(tab)`.
    FocusTab(TabId),
    /// `close_tab(tab)`.
    CloseTab(TabId),
    /// `spawn(space, title, argv, env, cwd)`.
    Spawn(
        WorkspaceId,
        String,
        Vec<String>,
        Vec<(String, Option<String>)>,
        PathBuf,
    ),
    /// `spawn_agent(...)`: the role, the task and the parent pane it named.
    SpawnAgent(AgentRole, Option<String>, Option<PaneId>),
    /// `list_agents()`.
    ListAgents,
    /// `split(pane, direction, ratio, cwd)`.
    Split(PaneId, Direction, f32, PathBuf),
    /// `close_pane(pane)`.
    ClosePane(PaneId),
    /// `show_chat(pane, chat_space)`.
    ShowChat(PaneId, String),
    /// `reopen_tab(pane)`.
    ReopenTab(PaneId),
    /// `write(pane, text, submit)`.
    Write(PaneId, String, bool),
    /// `keys(pane, keys)`.
    Keys(PaneId, Vec<Key>),
    /// `read(pane, lines)`.
    Read(PaneId, usize),
    /// `wait(pane, waited, timeout)`.
    Wait(PaneId, Waited, Duration),
    /// `kill(pane)`.
    Kill(PaneId),
    /// `agent_state(pane)`.
    AgentState(PaneId),
    /// `pane_process_group(pane)`.
    PaneProcessGroup(PaneId),
    /// `subscribe(timeout)`.
    Subscribe(Duration),
    /// `doc(space, name, body)`.
    Doc(WorkspaceId, String, String),
    /// `exec(argv, cwd)`.
    Exec(Vec<String>, PathBuf),
}

/// How a test scripted [`Host::close_tab`] for everything except a keeper tab.
///
/// It is the shape two callers need: a hand-off closes the outgoing agent's tab
/// and then the newcomer's, and the tests care about the one close that fails.
#[derive(Debug, Clone)]
enum TabClosePolicy {
    /// Every close but the keeper's fails with this reason.
    Refused(String),
    /// Every close but the keeper's answers "no such tab".
    Forgotten,
}

/// The record-keeping state behind the mutex.
#[derive(Debug)]
struct Inner {
    calls: Vec<Call>,
    /// shprd's marks on spaces: mark -> space id.
    marks: HashMap<String, WorkspaceId>,
    spaces: Vec<Workspace>,
    /// The folder each space was made for.
    folders: HashMap<WorkspaceId, PathBuf>,
    /// Coordinators, which keep a tab: listed by [`Host::list_coordinators`].
    coordinators: Vec<(Tab, AgentMeta)>,
    /// Tabs with the space that owns each, so listing stays scoped.
    tabs: Vec<(WorkspaceId, Tab)>,
    /// Tabs the window closed while their terminal kept running: still listed
    /// as running coordinators, until [`Host::reopen_tab`] gives them a tab.
    detached: Vec<(WorkspaceId, Tab)>,
    /// Headless agents: terminals with no tab and no space, by handle.
    agents: Vec<(Tab, AgentMeta)>,
    /// Headless agents `list_agents` no longer lists, because the host drew
    /// them into a tab; [`Host::agent_pane`] still finds them.
    unlisted_agents: BTreeSet<TabId>,
    panes: BTreeSet<PaneId>,
    /// What each pane's screen holds, and what a wait for output matches on.
    screens: HashMap<PaneId, String>,
    states: HashMap<PaneId, AgentState>,
    /// A scripted "not detected yet, then ready": how many more polls answer
    /// [`AgentState::Unknown`], and the state that follows.
    pending: HashMap<PaneId, (usize, AgentState)>,
    /// A screen that is still being painted: how many more reads answer the
    /// early text, and the text.
    pending_screens: HashMap<PaneId, (usize, String)>,
    /// Scripted foreground process group per pane; absent means "no group".
    process_groups: HashMap<PaneId, Option<u32>>,
    /// Panes a test scripted `close_pane` to refuse, with the reason.
    close_failures: HashMap<PaneId, String>,
    /// Panes a test scripted `read` to fail on, with the reason: a pane the
    /// host still knows, whose screen it will not hand over.
    read_failures: HashMap<PaneId, String>,
    /// Calls a test scripted to fail, by call name: how many more answers fail
    /// (`None` is every one) and with what reason.
    call_failures: HashMap<&'static str, (Option<u32>, String)>,
    /// Panes whose `agent_state` a test scripted to fail, with the reason.
    state_failures: HashMap<PaneId, String>,
    /// Tabs whose agent a test scripted as `live` (or not) regardless of its
    /// state: a host that still lists a finished agent as working.
    live_overrides: HashMap<TabId, bool>,
    /// Programs a test scripted to end, and with what code.
    exits: HashMap<PaneId, Option<i32>>,
    /// When set, a coordinator spawned from now on has already ended with this
    /// code and left this on its screen: a program that dies as it starts.
    exit_at_start: Option<(Option<i32>, String)>,
    /// The same for a worker's headless agent.
    worker_exit_at_start: Option<(Option<i32>, String)>,
    /// Panes that run another product's agent.
    foreign: HashSet<PaneId>,
    foreign_tabs: Vec<TabId>,
    mod_tabs: Vec<(WorkspaceId, TabId, String)>,
    /// Spaces a test scripted `close_space` to refuse, with the reason.
    space_close_failures: HashMap<WorkspaceId, String>,
    /// The answer a scripted `exec` gives.
    exec_answer: Option<Outcome>,
    /// The answer a scripted `doc` gives.
    doc_answer: Option<String>,
    events: VecDeque<MuxEvent>,
    next_space: usize,
    next_tab: usize,
    next_pane: usize,
    next_agent: usize,
}

/// What a headless agent was started as, for [`Host::list_agents`].
#[derive(Debug, Clone)]
struct AgentMeta {
    task: Option<String>,
    role: AgentRole,
    program: String,
    space: WorkspaceId,
}

impl Inner {
    fn fresh() -> Self {
        Self {
            calls: Vec::new(),
            marks: HashMap::new(),
            spaces: Vec::new(),
            folders: HashMap::new(),
            coordinators: Vec::new(),
            tabs: Vec::new(),
            detached: Vec::new(),
            agents: Vec::new(),
            unlisted_agents: BTreeSet::new(),
            panes: BTreeSet::new(),
            screens: HashMap::new(),
            states: HashMap::new(),
            pending: HashMap::new(),
            pending_screens: HashMap::new(),
            process_groups: HashMap::new(),
            close_failures: HashMap::new(),
            read_failures: HashMap::new(),
            call_failures: HashMap::new(),
            state_failures: HashMap::new(),
            live_overrides: HashMap::new(),
            exits: HashMap::new(),
            exit_at_start: None,
            worker_exit_at_start: None,
            foreign: HashSet::new(),
            foreign_tabs: Vec::new(),
            mod_tabs: Vec::new(),
            space_close_failures: HashMap::new(),
            exec_answer: None,
            doc_answer: None,
            events: VecDeque::new(),
            next_space: 0,
            next_tab: 0,
            next_pane: 0,
            next_agent: 0,
        }
    }

    /// Allocate the next deterministic pane id and remember it exists.
    fn new_pane(&mut self) -> PaneId {
        self.next_pane += 1;
        let pane = PaneId::new(format!("pane-{}", self.next_pane));
        self.panes.insert(pane.clone());
        pane
    }

    /// Allocate the id and root pane of a new tab in `space`.
    fn new_tab(&mut self, space: &WorkspaceId, title: &str) -> Tab {
        let root_pane = self.new_pane();
        self.next_tab += 1;
        let tab = Tab {
            id: TabId::new(format!("tab-{}", self.next_tab)),
            title: title.to_string(),
            root_pane,
        };
        self.tabs.push((space.clone(), tab.clone()));
        tab
    }

    /// Drop everything the fake remembers about a pane.
    fn forget_pane(&mut self, pane: &PaneId) {
        self.panes.remove(pane);
        self.screens.remove(pane);
        self.states.remove(pane);
        self.read_failures.remove(pane);
        self.exits.remove(pane);
    }

    /// Fail the way a real host does when the id is gone.
    /// Fails the named call when a test scripted it to, spending one of its
    /// scripted failures.
    fn scripted_failure(&mut self, call: &'static str) -> Result<()> {
        let Some((left, reason)) = self.call_failures.get_mut(call) else {
            return Ok(());
        };
        let reason = reason.clone();
        match left {
            Some(0) => {
                self.call_failures.remove(call);
                return Ok(());
            }
            Some(n) => *n -= 1,
            None => {}
        }
        Err(MuxError::command(call, reason))
    }

    fn require_pane(&self, pane: &PaneId) -> Result<()> {
        if self.panes.contains(pane) {
            Ok(())
        } else {
            Err(MuxError::not_found("pane", pane))
        }
    }

    /// The space with this id, if it exists.
    fn space(&self, id: &WorkspaceId) -> Option<&Workspace> {
        self.spaces.iter().find(|space| &space.id == id)
    }

    /// The tab with this id, if it exists.
    fn tab(&self, id: &TabId) -> Option<&Tab> {
        self.tabs
            .iter()
            .map(|(_, tab)| tab)
            .find(|tab| &tab.id == id)
    }
}

/// A [`Host`] that pretends, and remembers everything it was asked to do.
#[derive(Debug)]
pub struct FakeMux {
    caps: Capabilities,
    /// Whether a new space also gets the starter tab a real host makes.
    starter_tab: bool,
    /// Whether a pane with no scripted state reports a detected agent.
    ready: bool,
    /// The screen every pane with none of its own shows. A test that cannot know
    /// a pane's id before the call sets this, which is how a program's painted
    /// TUI is scripted through a spawn.
    default_screen: Option<String>,
    /// The reason `spawn` fails, when a test wants a host that cannot start a
    /// program.
    spawn_failure: Option<String>,
    /// The reason `spawn` is refused, when a test wants tuios without `admin`.
    spawn_forbidden: Option<String>,
    /// How many agent launches still start the agent and then answer
    /// [`MuxError::Timeout`], as a host does that answers too late.
    timeout_launches: std::sync::atomic::AtomicU32,
    /// The group every pane reports until a test scripts its own.
    default_group: Option<u32>,
    /// Whether `split` answers as a host that cannot split.
    split_refused: bool,
    /// Whether `close_pane` answers as a host that cannot close one.
    close_pane_refused: bool,
    /// The reason `close_pane` fails with a host error, when a test wants a
    /// host whose capability and runtime disagree.
    close_pane_failure: Option<String>,
    /// How this host answers `close_tab` for every tab but its keeper, when a
    /// test wanted a host that holds one tab open (or has forgotten it).
    tab_close: Option<TabClosePolicy>,
    /// The one tab `tab_close` leaves alone.
    tab_keep: Option<TabId>,
    inner: Mutex<Inner>,
}

impl Default for FakeMux {
    /// A fake claiming every capability, for tests that do not care which
    /// features the host has.
    fn default() -> Self {
        Self::new(Capabilities::all())
    }
}

impl FakeMux {
    /// A fake reporting exactly `caps` from `Host::capabilities`; this is how a
    /// test exercises a caller's degraded path.
    pub fn new(caps: Capabilities) -> Self {
        Self {
            caps,
            starter_tab: false,
            ready: false,
            default_screen: None,
            spawn_failure: None,
            spawn_forbidden: None,
            timeout_launches: std::sync::atomic::AtomicU32::new(0),
            default_group: None,
            split_refused: false,
            close_pane_refused: false,
            close_pane_failure: None,
            tab_close: None,
            tab_keep: None,
            inner: Mutex::new(Inner::fresh()),
        }
    }

    /// The capabilities this fake reports, without recording a call.
    pub fn caps(&self) -> Capabilities {
        self.caps
    }

    /// Make `create_space` also create the starter tab a real host makes,
    /// titled the way herdr titles it. Tests that lay out a space use this to
    /// see the tab a host would have left behind.
    pub fn with_starter_tab(mut self) -> Self {
        self.starter_tab = true;
        self
    }

    /// Report every unscripted pane as [`AgentState::Idle`], i.e. as an agent
    /// the host has already detected, so a caller waiting for readiness does
    /// not have to script a state for ids it cannot predict.
    pub fn with_ready_agent(mut self) -> Self {
        self.ready = true;
        self
    }

    /// Show `text` on every pane that has no screen of its own.
    ///
    /// A spawn makes the pane it will type into, so a test that wants to prove
    /// what a program's painted TUI looks like cannot name that pane first. This
    /// is that screen, for every pane the host makes.
    pub fn with_screen(mut self, text: impl Into<String>) -> Self {
        self.default_screen = Some(text.into());
        self
    }

    /// Make `spawn` fail with `reason` after recording the call, which is how a
    /// host that cannot start the CLI looks to a caller.
    pub fn failing_spawn(mut self, reason: impl Into<String>) -> Self {
        self.spawn_failure = Some(reason.into());
        self
    }

    /// Make the next `count` agent launches start the agent and still answer
    /// [`MuxError::Timeout`]: a host that did the work but answered too late.
    pub fn timing_out_launches(self, count: u32) -> Self {
        self.timeout_launches
            .store(count, std::sync::atomic::Ordering::SeqCst);
        self
    }

    /// Make `spawn` answer [`MuxError::Forbidden`] with `reason`, which is how
    /// tuios refuses `new-window` without the `admin` grant.
    pub fn forbidden_spawn(mut self, reason: impl Into<String>) -> Self {
        self.spawn_forbidden = Some(reason.into());
        self.caps.spawn = false;
        self
    }

    /// Report `group` as the foreground process group of every pane that has
    /// no scripted group of its own, which is how a test gives panes an
    /// identity before their ids exist.
    pub fn with_process_group(mut self, group: u32) -> Self {
        self.default_group = Some(group);
        self
    }

    /// Script what `pane_process_group` reports for `pane`: `Some` is a host
    /// that can tell, `None` a host that cannot. Registers the pane as existing
    /// if it was not already.
    pub fn set_process_group(&self, pane: &PaneId, group: Option<u32>) {
        if let Ok(mut inner) = self.lock() {
            inner.panes.insert(pane.clone());
            inner.process_groups.insert(pane.clone(), group);
        }
    }

    /// Make `close_pane` refuse `pane` alone, with `reason`.
    ///
    /// Everything else about the host keeps working, which is a host that still
    /// holds one pane it will not retire while the next close succeeds.
    pub fn failing_close_of(&self, pane: &PaneId, reason: impl Into<String>) {
        if let Ok(mut inner) = self.lock() {
            inner.close_failures.insert(pane.clone(), reason.into());
        }
    }

    /// Make `close_tab` fail for every tab but `keep`, with `reason`.
    ///
    /// `None` means every close fails, which is a host that holds the lot. The
    /// call is still recorded, so a test can see shprd tried.
    pub fn failing_tab_closes(
        &mut self,
        keep: Option<&TabId>,
        reason: impl Into<String>,
    ) -> &mut Self {
        self.tab_close = Some(TabClosePolicy::Refused(reason.into()));
        self.tab_keep = keep.cloned();
        self
    }

    /// Make `close_tab` answer [`MuxError::NotFound`] for every tab but `keep`:
    /// a host that has already forgotten the tab shprd is tidying up.
    pub fn forgetting_tab_closes(&mut self, keep: Option<&TabId>) -> &mut Self {
        self.tab_close = Some(TabClosePolicy::Forgotten);
        self.tab_keep = keep.cloned();
        self
    }

    /// Make `close_space` refuse `space` alone, with `reason`: a space the host
    /// keeps while every other close succeeds.
    pub fn failing_space_close_of(&self, space: &WorkspaceId, reason: impl Into<String>) {
        if let Ok(mut inner) = self.lock() {
            inner
                .space_close_failures
                .insert(space.clone(), reason.into());
        }
    }

    /// Make `read` fail for `pane` alone with `reason`, registering the pane as
    /// existing if it was not already: a pane the host knows and will still type
    /// into, whose screen it refuses to show.
    pub fn failing_read_of(&self, pane: &PaneId, reason: impl Into<String>) {
        if let Ok(mut inner) = self.lock() {
            inner.panes.insert(pane.clone());
            inner.read_failures.insert(pane.clone(), reason.into());
        }
    }

    /// Make the next `times` answers of a call fail with a host error (`None`:
    /// every answer). `call` is one of `list_agents`, `list_coordinators`,
    /// `list_spaces`, `list_tabs` or `agent_state`.
    pub fn failing_call(&self, call: &'static str, times: Option<u32>, reason: impl Into<String>) {
        if let Ok(mut inner) = self.lock() {
            inner.call_failures.insert(call, (times, reason.into()));
        }
    }

    /// Stop `list_agents` listing the headless agent `handle` while the agent
    /// keeps running, as a real host does once the terminal is placed in a tab.
    pub fn unlist_agent(&self, handle: &TabId) {
        if let Ok(mut inner) = self.lock() {
            inner.unlisted_agents.insert(handle.clone());
        }
    }

    /// Make `agent_state` fail for `pane` alone with a host error: one slow or
    /// broken answer among healthy ones.
    pub fn failing_state_of(&self, pane: &PaneId, reason: impl Into<String>) {
        if let Ok(mut inner) = self.lock() {
            inner.state_failures.insert(pane.clone(), reason.into());
        }
    }

    /// Script whether the host lists `tab`'s agent as live, whatever its state:
    /// `false` with a `Working` state is a finished agent with a stale state.
    pub fn set_live(&self, tab: &TabId, live: bool) {
        if let Ok(mut inner) = self.lock() {
            inner.live_overrides.insert(tab.clone(), live);
        }
    }

    /// Make `split` answer [`MuxError::Unsupported`], which is how a host
    /// without splits looks to a caller that checks the capability.
    pub fn without_split(mut self) -> Self {
        self.split_refused = true;
        self.caps.split = false;
        self
    }

    /// Make the fake a host without single-pane closes: the capability says so
    /// and `close_pane` answers [`MuxError::Unsupported`], the two agreeing the
    /// way a real adapter's do.
    pub fn without_close_pane(mut self) -> Self {
        self.caps.close_pane = false;
        self.close_pane_refused = true;
        self
    }

    /// Make the fake a host whose only way in is paste-then-submit: the
    /// capability says so and a `write` without submit answers
    /// [`MuxError::Unsupported`], the two agreeing the way a real adapter's do.
    pub fn without_typing_unsubmitted(mut self) -> Self {
        self.caps.type_without_submit = false;
        self
    }

    /// Make the fake a host without whole-space closes: the capability says so
    /// and `close_space` answers [`MuxError::Unsupported`], so a caller's
    /// tab-by-tab fallback is the only way its space can go away.
    pub fn without_close_space(mut self) -> Self {
        self.caps.close_space = false;
        self
    }

    /// Keep [`Capabilities::close_pane`] true but make `close_pane` fail with
    /// `reason` anyway, which is how a host that lost the pane its capability
    /// promised looks to a caller.
    pub fn failing_close_pane(mut self, reason: impl Into<String>) -> Self {
        self.close_pane_failure = Some(reason.into());
        self
    }

    /// From now on, a coordinator the host starts ends at once with `code`,
    /// leaving `screen` behind (`None`: starts normally again).
    pub fn exit_coordinators_at_start(&self, ended: Option<(Option<i32>, String)>) {
        if let Ok(mut inner) = self.lock() {
            inner.exit_at_start = ended;
        }
    }

    /// From now on, a worker agent the host starts ends at once with `code`,
    /// leaving `screen` behind (`None`: starts normally again).
    pub fn exit_workers_at_start(&self, ended: Option<(Option<i32>, String)>) {
        if let Ok(mut inner) = self.lock() {
            inner.worker_exit_at_start = ended;
        }
    }

    /// Mark `pane` as running another product's agent
    /// ([`Host::is_foreign_agent`]).
    pub fn mark_foreign(&self, pane: &PaneId) {
        if let Ok(mut inner) = self.lock() {
            inner.foreign.insert(pane.clone());
        }
    }

    /// A tab the window draws a mod in and no terminal: another product's chat
    /// tab. [`Host::list_tabs`] does not list it, [`Host::tab_names`] does.
    pub fn with_mod_tab(&self, space: &WorkspaceId, id: &str, title: &str) -> TabId {
        if let Ok(mut inner) = self.lock() {
            inner
                .mod_tabs
                .push((space.clone(), TabId::new(id), title.to_string()));
        }
        TabId::new(id)
    }

    /// The person closes `tab` in the window: its terminal keeps running (a
    /// coordinator stays listed as running) and the tab is gone from
    /// [`Host::list_tabs`] until [`Host::reopen_tab`].
    pub fn detach_tab(&self, tab: &TabId) {
        if let Ok(mut inner) = self.lock()
            && let Some(at) = inner
                .tabs
                .iter()
                .position(|(_, existing)| &existing.id == tab)
        {
            let gone = inner.tabs.remove(at);
            inner.detached.push(gone);
        }
    }

    /// Say another product's agent claims `tab` as its own
    /// ([`Host::foreign_agent_tabs`]).
    pub fn mark_foreign_tab(&self, tab: &TabId) {
        if let Ok(mut inner) = self.lock() {
            inner.foreign_tabs.push(tab.clone());
        }
    }

    /// Script the program in `pane` to have ended with `code`, which is what
    /// `wait(.., Waited::Exit, ..)` and `exit_of` see.
    pub fn set_exited(&self, pane: &PaneId, code: Option<i32>) {
        if let Ok(mut inner) = self.lock() {
            inner.panes.insert(pane.clone());
            inner.exits.insert(pane.clone(), code);
            inner.states.insert(pane.clone(), AgentState::Done);
        }
    }

    /// Script a space to hold the pane it was created with, so a test can list a
    /// space's tabs before it spawns anything into it.
    pub fn with_pane(&self, space: &WorkspaceId, title: &str) -> Tab {
        match self.lock() {
            Ok(mut inner) => inner.new_tab(space, title),
            Err(_) => Tab {
                id: TabId::new("tab-unavailable"),
                title: title.to_string(),
                root_pane: PaneId::new("pane-unavailable"),
            },
        }
    }

    /// Script a tab with a chosen id, as a window gives a tab made from a label.
    pub fn with_tab_id(&self, space: &WorkspaceId, id: &str, title: &str) -> Tab {
        let Ok(mut inner) = self.lock() else {
            return Tab {
                id: TabId::new(id),
                title: title.to_string(),
                root_pane: PaneId::new("pane-unavailable"),
            };
        };
        let mut tab = inner.new_tab(space, title);
        let old = tab.id.clone();
        tab.id = TabId::new(id);
        for (_, existing) in inner.tabs.iter_mut() {
            if existing.id == old {
                existing.id = tab.id.clone();
            }
        }
        tab
    }

    /// Every call made so far, oldest first.
    pub fn calls(&self) -> Vec<Call> {
        self.lock()
            .map(|inner| inner.calls.clone())
            .unwrap_or_default()
    }

    /// Take the recorded calls, leaving the log empty.
    pub fn take_calls(&self) -> Vec<Call> {
        self.lock()
            .map(|mut inner| std::mem::take(&mut inner.calls))
            .unwrap_or_default()
    }

    /// Script what `read` returns for `pane`, registering the pane as existing
    /// if it was not already.
    pub fn set_screen(&self, pane: &PaneId, text: impl Into<String>) {
        if let Ok(mut inner) = self.lock() {
            inner.panes.insert(pane.clone());
            inner.screens.insert(pane.clone(), text.into());
        }
    }

    /// Script a screen that changes as a program paints it: the first `reads`
    /// reads answer `early`, and every read after them the screen last set.
    ///
    /// This is what a TUI looks like between its first paint and its prompt: a
    /// pane that has drawn something is not yet a pane that can take a turn.
    /// Registers the pane as existing if it was not already.
    pub fn set_screen_after(&self, pane: &PaneId, reads: usize, early: impl Into<String>) {
        if let Ok(mut inner) = self.lock() {
            inner.panes.insert(pane.clone());
            inner
                .pending_screens
                .insert(pane.clone(), (reads, early.into()));
        }
    }

    /// Script what `agent_state` reports for `pane`, registering the pane as
    /// existing if it was not already.
    pub fn set_state(&self, pane: &PaneId, state: AgentState) {
        if let Ok(mut inner) = self.lock() {
            inner.panes.insert(pane.clone());
            inner.states.insert(pane.clone(), state);
        }
    }

    /// Script a pane that is not an agent yet: `polls` consecutive
    /// `agent_state` calls answer [`AgentState::Unknown`], and every call after
    /// them answers `state`. Later polls keep answering `state`, so a waiter
    /// that sleeps between polls converges.
    pub fn set_state_after(&self, pane: &PaneId, polls: usize, state: AgentState) {
        if let Ok(mut inner) = self.lock() {
            inner.panes.insert(pane.clone());
            inner.pending.insert(pane.clone(), (polls, state));
        }
    }

    /// Script what `exec` answers: the exit code, and the output a caller reads
    /// from the [`Outcome`].
    pub fn set_exec_answer(&self, code: Option<i32>, output: impl Into<String>) {
        if let Ok(mut inner) = self.lock() {
            inner.exec_answer = Some(Outcome {
                exited: true,
                exit_code: code,
                output: Some(output.into()),
            });
        }
    }

    /// Script what `doc` answers: the handle the host would give back.
    pub fn set_doc_answer(&self, handle: impl Into<String>) {
        if let Ok(mut inner) = self.lock() {
            inner.doc_answer = Some(handle.into());
        }
    }

    /// Rename a space the way a person does in the window: the id and the mark
    /// stay, the display name changes.
    pub fn rename_space(&self, space: &WorkspaceId, name: &str) {
        if let Ok(mut inner) = self.lock()
            && let Some(found) = inner.spaces.iter_mut().find(|found| &found.id == space)
        {
            found.name = name.to_string();
        }
    }

    /// A space a person or an older shprd made: `name`, open on `folder`, with
    /// no mark.
    pub fn add_space(&self, name: &str, folder: &Path) -> WorkspaceId {
        let space = self.create_space(name, folder).ok();
        space
            .map(|space| space.id)
            .unwrap_or_else(|| WorkspaceId::new("none"))
    }

    /// Queue an event for the next `subscribe` call.
    pub fn push_event(&self, event: MuxEvent) {
        if let Ok(mut inner) = self.lock() {
            inner.events.push_back(event);
        }
    }

    /// Acquire the state, turning a poisoned lock into an ordinary error.
    fn lock(&self) -> Result<MutexGuard<'_, Inner>> {
        self.inner
            .lock()
            .map_err(|_| MuxError::command("fake mux", "state mutex is poisoned"))
    }
}

impl Host for FakeMux {
    fn capabilities(&self) -> Capabilities {
        if let Ok(mut inner) = self.lock() {
            inner.calls.push(Call::Capabilities);
        }
        self.caps
    }

    fn find_space(&self, name: &str) -> Result<Option<Workspace>> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::FindSpace(name.to_string()));
        Ok(inner
            .spaces
            .iter()
            .find(|space| space.name == name)
            .cloned())
    }

    fn marked_space(&self, mark: &str) -> Result<Option<Workspace>> {
        let inner = self.lock()?;
        Ok(inner
            .marks
            .get(mark)
            .and_then(|id| inner.spaces.iter().find(|space| &space.id == id))
            .cloned())
    }

    fn mark_space(&self, space: &WorkspaceId, mark: &str) -> Result<()> {
        let mut inner = self.lock()?;
        if inner.space(space).is_none() {
            return Err(MuxError::not_found("space", space));
        }
        inner.marks.insert(mark.to_string(), space.clone());
        Ok(())
    }

    fn rename_space(&self, space: &WorkspaceId, name: &str) -> Result<()> {
        let mut inner = self.lock()?;
        match inner.spaces.iter_mut().find(|found| &found.id == space) {
            Some(found) => {
                found.name = name.to_string();
                Ok(())
            }
            None => Err(MuxError::not_found("space", space)),
        }
    }

    fn spaces_in_folder(&self, folder: &Path) -> Result<Vec<Workspace>> {
        let inner = self.lock()?;
        Ok(inner
            .spaces
            .iter()
            .filter(|space| inner.folders.get(&space.id).is_some_and(|at| at == folder))
            .cloned()
            .collect())
    }

    fn list_coordinators(&self) -> Result<Vec<LiveAgent>> {
        let mut inner = self.lock()?;
        inner.scripted_failure("list_coordinators")?;
        Ok(inner
            .coordinators
            .iter()
            .enumerate()
            .filter(|(_, (tab, _))| {
                inner.tabs.iter().any(|(_, kept)| kept.id == tab.id)
                    || inner.detached.iter().any(|(_, gone)| gone.id == tab.id)
            })
            // As the real host does, another product's agent is not listed.
            .filter(|(_, (tab, _))| !inner.foreign.contains(&tab.root_pane))
            .map(|(order, (tab, meta))| {
                let state = inner
                    .states
                    .get(&tab.root_pane)
                    .copied()
                    .unwrap_or(AgentState::Idle);
                LiveAgent {
                    live: state != AgentState::Done,
                    state,
                    tab: tab.clone(),
                    task: None,
                    role: AgentRole::Coordinator,
                    program: meta.program.clone(),
                    space: meta.space.clone(),
                    started_ms: Some(order as u64 + 1),
                    ended_ms: None,
                }
            })
            .collect())
    }

    fn list_spaces(&self) -> Result<Vec<Workspace>> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::ListSpaces);
        inner.scripted_failure("list_spaces")?;
        if !self.caps.list_spaces {
            return Err(MuxError::Unsupported("listing spaces"));
        }
        Ok(inner.spaces.clone())
    }

    /// Records the lookup before it answers it, so a caller's plan is visible
    /// even when the space is already there.
    fn ensure_space(&self, name: &str, cwd: &Path) -> Result<Workspace> {
        {
            let mut inner = self.lock()?;
            inner
                .calls
                .push(Call::EnsureSpace(name.to_string(), cwd.into()));
        }
        if let Some(space) = self.find_space(name)? {
            return Ok(space);
        }
        match self.create_space(name, cwd) {
            Ok(space) => Ok(space),
            Err(err) => match self.find_space(name) {
                Ok(Some(space)) => Ok(space),
                _ => Err(err),
            },
        }
    }

    fn create_space(&self, name: &str, cwd: &Path) -> Result<Workspace> {
        let mut inner = self.lock()?;
        inner
            .calls
            .push(Call::CreateSpace(name.to_string(), cwd.into()));
        inner.next_space += 1;
        let space = Workspace {
            id: WorkspaceId::new(format!("space-{}", inner.next_space)),
            name: name.to_string(),
        };
        inner.spaces.push(space.clone());
        inner.folders.insert(space.id.clone(), cwd.to_path_buf());
        if self.starter_tab {
            inner.new_tab(&space.id, "1");
        }
        Ok(space)
    }

    fn close_space(&self, space: &WorkspaceId) -> Result<()> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::CloseSpace(space.clone()));
        if !self.caps.close_space {
            return Err(MuxError::Unsupported("closing a space"));
        }
        if let Some(reason) = inner.space_close_failures.get(space) {
            return Err(MuxError::command("close space", reason.clone()));
        }
        if inner.space(space).is_none() {
            return Err(MuxError::not_found("space", space));
        }
        // Closing a space takes its tabs and their panes, as a real host does.
        let gone: Vec<PaneId> = inner
            .tabs
            .iter()
            .filter(|(owner, _)| owner == space)
            .map(|(_, tab)| tab.root_pane.clone())
            .collect();
        for pane in gone {
            inner.panes.remove(&pane);
            inner.screens.remove(&pane);
            inner.states.remove(&pane);
            inner.read_failures.remove(&pane);
            inner.exits.remove(&pane);
        }
        inner.tabs.retain(|(owner, _)| owner != space);
        inner.spaces.retain(|existing| &existing.id != space);
        Ok(())
    }

    fn focus_space(&self, space: &WorkspaceId) -> Result<()> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::FocusSpace(space.clone()));
        if inner.space(space).is_none() {
            return Err(MuxError::not_found("space", space));
        }
        Ok(())
    }

    fn list_tabs(&self, space: &WorkspaceId) -> Result<Vec<Tab>> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::ListTabs(space.clone()));
        inner.scripted_failure("list_tabs")?;
        if inner.space(space).is_none() {
            return Err(MuxError::not_found("space", space));
        }
        Ok(inner
            .tabs
            .iter()
            .filter(|(owner, _)| owner == space)
            .map(|(_, tab)| tab.clone())
            .collect())
    }

    fn rename_tab(&self, tab: &TabId, title: &str) -> Result<()> {
        let mut inner = self.lock()?;
        inner
            .calls
            .push(Call::RenameTab(tab.clone(), title.to_string()));
        if inner.tab(tab).is_none() {
            return Err(MuxError::not_found("tab", tab));
        }
        for (_, existing) in inner.tabs.iter_mut() {
            if &existing.id == tab {
                existing.title = title.to_string();
            }
        }
        Ok(())
    }

    fn focus_tab(&self, tab: &TabId) -> Result<()> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::FocusTab(tab.clone()));
        if inner.tab(tab).is_none() {
            return Err(MuxError::not_found("tab", tab));
        }
        Ok(())
    }

    fn tab_names(&self, space: &WorkspaceId) -> Result<Vec<(TabId, String)>> {
        let mut names: Vec<(TabId, String)> = self
            .list_tabs(space)?
            .into_iter()
            .map(|tab| (tab.id, tab.title))
            .collect();
        let inner = self.lock()?;
        names.extend(
            inner
                .mod_tabs
                .iter()
                .filter(|(owner, _, _)| owner == space)
                .map(|(_, id, title)| (id.clone(), title.clone())),
        );
        Ok(names)
    }

    fn close_tab(&self, tab: &TabId) -> Result<()> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::CloseTab(tab.clone()));
        if let Some(at) = inner.mod_tabs.iter().position(|(_, id, _)| id == tab) {
            inner.mod_tabs.remove(at);
            return Ok(());
        }
        let kept = self.tab_keep.as_ref() == Some(tab);
        if !kept {
            match &self.tab_close {
                Some(TabClosePolicy::Refused(reason)) => {
                    return Err(MuxError::command("close tab", reason.clone()));
                }
                Some(TabClosePolicy::Forgotten) => {
                    return Err(MuxError::not_found("tab", tab));
                }
                None => {}
            }
        }
        if let Some(at) = inner
            .agents
            .iter()
            .position(|(handle, _)| &handle.id == tab)
        {
            let (found, _) = inner.agents.remove(at);
            inner.forget_pane(&found.root_pane);
            return Ok(());
        }
        let Some(found) = inner.tab(tab).cloned() else {
            return Err(MuxError::not_found("tab", tab));
        };
        inner.tabs.retain(|(_, existing)| &existing.id != tab);
        inner.panes.remove(&found.root_pane);
        inner.screens.remove(&found.root_pane);
        inner.states.remove(&found.root_pane);
        inner.read_failures.remove(&found.root_pane);
        inner.exits.remove(&found.root_pane);
        Ok(())
    }

    fn spawn(
        &self,
        space: &WorkspaceId,
        title: &str,
        argv: &[String],
        env: &[(String, Option<String>)],
        cwd: &Path,
    ) -> Result<Tab> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::Spawn(
            space.clone(),
            title.to_string(),
            argv.to_vec(),
            env.to_vec(),
            cwd.into(),
        ));
        if let Some(reason) = &self.spawn_forbidden {
            return Err(MuxError::forbidden("spawn", reason.clone()));
        }
        if !self.caps.spawn {
            return Err(MuxError::Unsupported("spawning a program"));
        }
        if let Some(reason) = &self.spawn_failure {
            return Err(MuxError::command("spawn", reason.clone()));
        }
        if inner.space(space).is_none() {
            return Err(MuxError::not_found("space", space));
        }
        Ok(inner.new_tab(space, title))
    }

    fn spawn_agent(&self, launch: &AgentLaunch<'_>) -> Result<Tab> {
        // A coordinator keeps its tab, and a host with no headless agents keeps
        // every agent's: both are the ordinary spawn.
        if !self.caps.headless_agents || launch.role == AgentRole::Coordinator {
            {
                let mut inner = self.lock()?;
                inner.calls.push(Call::SpawnAgent(
                    launch.role,
                    launch.task.map(str::to_string),
                    launch.parent.cloned(),
                ));
            }
            let tab = self.spawn(
                launch.space,
                launch.title,
                launch.argv,
                launch.env,
                launch.cwd,
            )?;
            if launch.role == AgentRole::Coordinator {
                let mut inner = self.lock()?;
                inner.coordinators.push((
                    tab.clone(),
                    AgentMeta {
                        task: None,
                        role: launch.role,
                        program: launch.program.to_string(),
                        space: launch.space.clone(),
                    },
                ));
                if let Some((code, screen)) = inner.exit_at_start.clone() {
                    inner.panes.insert(tab.root_pane.clone());
                    inner.exits.insert(tab.root_pane.clone(), code);
                    inner.states.insert(tab.root_pane.clone(), AgentState::Done);
                    inner.screens.insert(tab.root_pane.clone(), screen);
                }
            }
            return Ok(tab);
        }
        let mut inner = self.lock()?;
        inner.calls.push(Call::SpawnAgent(
            launch.role,
            launch.task.map(str::to_string),
            launch.parent.cloned(),
        ));
        inner.calls.push(Call::Spawn(
            launch.space.clone(),
            launch.title.to_string(),
            launch.argv.to_vec(),
            launch.env.to_vec(),
            launch.cwd.into(),
        ));
        if let Some(reason) = &self.spawn_forbidden {
            return Err(MuxError::forbidden("spawn", reason.clone()));
        }
        if let Some(reason) = &self.spawn_failure {
            return Err(MuxError::command("spawn", reason.clone()));
        }
        let root_pane = inner.new_pane();
        inner.next_agent += 1;
        let tab = Tab {
            id: TabId::new(format!("agent-{}", inner.next_agent)),
            title: launch.title.to_string(),
            root_pane,
        };
        inner.agents.push((
            tab.clone(),
            AgentMeta {
                task: launch.task.map(str::to_string),
                role: launch.role,
                program: launch.program.to_string(),
                space: launch.space.clone(),
            },
        ));
        if let Some((code, screen)) = inner.worker_exit_at_start.clone() {
            inner.panes.insert(tab.root_pane.clone());
            inner.exits.insert(tab.root_pane.clone(), code);
            inner.states.insert(tab.root_pane.clone(), AgentState::Done);
            inner.screens.insert(tab.root_pane.clone(), screen);
        }
        let timing_out = self
            .timeout_launches
            .try_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |left| left.checked_sub(1),
            )
            .is_ok();
        if timing_out {
            return Err(MuxError::timeout("spawn", "the host answered too late"));
        }
        Ok(tab)
    }

    fn agent_pane(&self, handle: &TabId) -> Result<Option<PaneId>> {
        let inner = self.lock()?;
        Ok(inner
            .agents
            .iter()
            .find(|(tab, _)| &tab.id == handle)
            .map(|(tab, _)| tab.root_pane.clone()))
    }

    fn list_agents(&self) -> Result<Vec<LiveAgent>> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::ListAgents);
        inner.scripted_failure("list_agents")?;
        let agents = inner.agents.clone();
        Ok(agents
            .into_iter()
            .filter(|(tab, _)| !inner.unlisted_agents.contains(&tab.id))
            .map(|(tab, meta)| {
                let state = inner
                    .states
                    .get(&tab.root_pane)
                    .copied()
                    .unwrap_or(if self.ready {
                        AgentState::Idle
                    } else {
                        AgentState::Unknown
                    });
                LiveAgent {
                    live: inner
                        .live_overrides
                        .get(&tab.id)
                        .copied()
                        .unwrap_or(state != AgentState::Done),
                    state,
                    tab,
                    task: meta.task,
                    role: meta.role,
                    program: meta.program,
                    space: meta.space,
                    started_ms: None,
                    ended_ms: None,
                }
            })
            .collect())
    }

    fn split(&self, pane: &PaneId, direction: Direction, ratio: f32, cwd: &Path) -> Result<PaneId> {
        let mut inner = self.lock()?;
        inner
            .calls
            .push(Call::Split(pane.clone(), direction, ratio, cwd.into()));
        if self.split_refused || !self.caps.split {
            return Err(MuxError::Unsupported("splitting a pane"));
        }
        inner.require_pane(pane)?;
        Ok(inner.new_pane())
    }

    fn show_chat(&self, pane: &PaneId, chat_space: &str) -> Result<()> {
        let mut inner = self.lock()?;
        inner
            .calls
            .push(Call::ShowChat(pane.clone(), chat_space.to_string()));
        inner.require_pane(pane)
    }

    fn reopen_tab(&self, pane: &PaneId) -> Result<()> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::ReopenTab(pane.clone()));
        let Some(at) = inner
            .detached
            .iter()
            .position(|(_, tab)| &tab.root_pane == pane)
        else {
            return Err(MuxError::not_found("pane", pane));
        };
        let (space, tab) = inner.detached.remove(at);
        inner.tabs.push((space, tab));
        Ok(())
    }

    fn close_pane(&self, pane: &PaneId) -> Result<()> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::ClosePane(pane.clone()));
        if self.close_pane_refused || !self.caps.close_pane {
            return Err(MuxError::Unsupported("closing a pane"));
        }
        if let Some(reason) = &self.close_pane_failure {
            return Err(MuxError::command("the fake host", reason.clone()));
        }
        if let Some(reason) = inner.close_failures.get(pane) {
            return Err(MuxError::command("the fake host", reason.clone()));
        }
        inner.require_pane(pane)?;
        inner.panes.remove(pane);
        inner.screens.remove(pane);
        inner.states.remove(pane);
        inner.read_failures.remove(pane);
        inner.exits.remove(pane);
        Ok(())
    }

    fn write(&self, pane: &PaneId, text: &str, submit: bool) -> Result<()> {
        let mut inner = self.lock()?;
        inner
            .calls
            .push(Call::Write(pane.clone(), text.to_string(), submit));
        if !submit && !self.caps.type_without_submit {
            return Err(MuxError::Unsupported("typing text without submitting it"));
        }
        inner.require_pane(pane)
    }

    fn keys(&self, pane: &PaneId, keys: &[Key]) -> Result<()> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::Keys(pane.clone(), keys.to_vec()));
        if !self.caps.keys {
            return Err(MuxError::Unsupported("pressing keys"));
        }
        inner.require_pane(pane)
    }

    fn read(&self, pane: &PaneId, lines: usize) -> Result<String> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::Read(pane.clone(), lines));
        inner.require_pane(pane)?;
        if let Some(reason) = inner.read_failures.get(pane) {
            return Err(MuxError::command("read", reason.clone()));
        }
        if let Some((reads, early)) = inner.pending_screens.get_mut(pane)
            && *reads > 0
        {
            *reads -= 1;
            return Ok(early.clone());
        }
        Ok(inner
            .screens
            .get(pane)
            .cloned()
            .or_else(|| self.default_screen.clone())
            .unwrap_or_default())
    }

    /// The fake answers in one call, as a host with [`Capabilities::wait`]
    /// does: it reads the scripted answer rather than sleeping. A scripted exit
    /// always wins, so a test that only cares about the exit need not script a
    /// screen.
    fn wait(&self, pane: &PaneId, wanted: &Waited, timeout: Duration) -> Result<Outcome> {
        let mut inner = self.lock()?;
        inner
            .calls
            .push(Call::Wait(pane.clone(), wanted.clone(), timeout));
        inner.require_pane(pane)?;
        if matches!(wanted, Waited::Exit | Waited::Either(_))
            && let Some(code) = inner.exits.get(pane)
        {
            return Ok(Outcome::exited(*code));
        }
        if let Waited::Output(text) | Waited::Either(text) = wanted {
            let screen = inner.screens.get(pane).cloned().unwrap_or_default();
            if screen.contains(text.as_str()) {
                return Ok(Outcome::matched(screen));
            }
        }
        Ok(Outcome::running())
    }

    fn kill(&self, pane: &PaneId) -> Result<()> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::Kill(pane.clone()));
        if !self.caps.kill {
            return Err(MuxError::Unsupported("killing a pane's program"));
        }
        inner.require_pane(pane)?;
        inner.exits.insert(pane.clone(), None);
        inner.states.insert(pane.clone(), AgentState::Done);
        Ok(())
    }

    fn foreign_agent_tabs(&self) -> Vec<TabId> {
        self.lock()
            .map(|inner| inner.foreign_tabs.clone())
            .unwrap_or_default()
    }

    fn is_foreign_agent(&self, pane: &PaneId) -> bool {
        self.lock()
            .map(|inner| inner.foreign.contains(pane))
            .unwrap_or(false)
    }

    fn exit_of(&self, pane: &PaneId) -> Result<Option<Outcome>> {
        let inner = self.lock()?;
        inner.require_pane(pane)?;
        Ok(inner.exits.get(pane).map(|code| Outcome::exited(*code)))
    }

    fn pane_process_group(&self, pane: &PaneId) -> Result<Option<u32>> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::PaneProcessGroup(pane.clone()));
        inner.require_pane(pane)?;
        if let Some(group) = inner.process_groups.get(pane) {
            return Ok(*group);
        }
        Ok(self.default_group)
    }

    fn agent_state(&self, pane: &PaneId) -> Result<AgentState> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::AgentState(pane.clone()));
        inner.scripted_failure("agent_state")?;
        if let Some(reason) = inner.state_failures.get(pane) {
            return Err(MuxError::command("agent_state", reason.clone()));
        }
        inner.require_pane(pane)?;
        if let Some((polls, state)) = inner.pending.get_mut(pane) {
            if *polls == 0 {
                return Ok(*state);
            }
            *polls -= 1;
            return Ok(AgentState::Unknown);
        }
        if let Some(state) = inner.states.get(pane) {
            return Ok(*state);
        }
        Ok(if self.ready {
            AgentState::Idle
        } else {
            AgentState::Unknown
        })
    }

    /// Never blocks: everything queued is returned at once, and an empty queue
    /// returns immediately regardless of `timeout`.
    fn subscribe(&self, timeout: Duration) -> Result<Vec<MuxEvent>> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::Subscribe(timeout));
        Ok(inner.events.drain(..).collect())
    }

    fn doc(&self, space: &WorkspaceId, name: &str, body: &str) -> Result<String> {
        let mut inner = self.lock()?;
        inner
            .calls
            .push(Call::Doc(space.clone(), name.to_string(), body.to_string()));
        if !self.caps.doc {
            return Err(MuxError::Unsupported("opening a document"));
        }
        inner.require_space(space)?;
        Ok(inner
            .doc_answer
            .clone()
            .unwrap_or_else(|| format!("doc:{name}")))
    }

    fn exec(&self, argv: &[String], cwd: &Path) -> Result<Outcome> {
        let mut inner = self.lock()?;
        inner.calls.push(Call::Exec(argv.to_vec(), cwd.into()));
        if !self.caps.exec {
            return Err(MuxError::Unsupported("running a one-shot command"));
        }
        Ok(inner.exec_answer.clone().unwrap_or_default())
    }
}

impl Inner {
    /// Fail the way a real host does when a space id is gone.
    fn require_space(&self, space: &WorkspaceId) -> Result<()> {
        if self.space(space).is_some() {
            Ok(())
        } else {
            Err(MuxError::not_found("space", space))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Call, FakeMux};
    use crate::types::{
        AgentState, Capabilities, Direction, Key, MuxError, MuxEvent, Outcome, PaneId, TabId,
        Waited, WorkspaceId,
    };
    use crate::{AgentLaunch, AgentRole, Host};
    use std::fmt::Display;
    use std::path::Path;
    use std::time::Duration;

    /// Unwrap like a test wants to, without tripping the `unwrap_used` lint.
    fn ok<T, E: Display>(result: Result<T, E>) -> T {
        match result {
            Ok(value) => value,
            Err(error) => panic!("expected Ok, got: {error}"),
        }
    }

    fn fixture() -> (FakeMux, WorkspaceId, crate::types::Tab) {
        let mux = FakeMux::default();
        let space = ok(mux.create_space("shprd · repo · r1 · T1", Path::new("/tmp/repo")));
        let tab = ok(mux.spawn(
            &space.id,
            "claude·T1",
            &["claude".to_string()],
            &[],
            Path::new("/tmp/repo"),
        ));
        (mux, space.id, tab)
    }

    #[test]
    fn records_every_call_in_order() {
        let (mux, space, tab) = fixture();
        ok(mux.focus_tab(&tab.id));
        ok(mux.split(&tab.root_pane, Direction::Right, 0.5, Path::new("/tmp")));
        let calls = mux.calls();
        assert_eq!(
            calls,
            vec![
                Call::CreateSpace("shprd · repo · r1 · T1".to_string(), "/tmp/repo".into()),
                Call::Spawn(
                    space,
                    "claude·T1".to_string(),
                    vec!["claude".to_string()],
                    vec![],
                    "/tmp/repo".into()
                ),
                Call::FocusTab(tab.id.clone()),
                Call::Split(tab.root_pane.clone(), Direction::Right, 0.5, "/tmp".into()),
            ]
        );
        assert!(mux.take_calls().len() == 4);
        assert!(mux.calls().is_empty());
    }

    #[test]
    fn unknown_ids_are_not_found() {
        let mux = FakeMux::default();
        let pane = PaneId::new("pane-404");
        assert!(matches!(
            mux.read(&pane, 10),
            Err(MuxError::NotFound { what: "pane", .. })
        ));
        assert!(matches!(
            mux.write(&pane, "hi", true),
            Err(MuxError::NotFound { .. })
        ));
        assert!(matches!(
            mux.agent_state(&pane),
            Err(MuxError::NotFound { .. })
        ));
        assert!(matches!(
            mux.close_tab(&TabId::new("tab-404")),
            Err(MuxError::NotFound { what: "tab", .. })
        ));
        assert!(matches!(
            mux.list_tabs(&WorkspaceId::new("space-404")),
            Err(MuxError::NotFound { what: "space", .. })
        ));
        assert!(matches!(
            mux.close_space(&WorkspaceId::new("space-404")),
            Err(MuxError::NotFound { what: "space", .. })
        ));
    }

    #[test]
    fn scripted_screen_state_and_events_round_trip() {
        let (mux, _, tab) = fixture();
        let pane = tab.root_pane.clone();
        mux.set_screen(&pane, "working…\n> branch m4.1");
        assert_eq!(ok(mux.read(&pane, 5)), "working…\n> branch m4.1");
        assert_eq!(ok(mux.agent_state(&pane)), AgentState::Unknown);
        mux.set_state(&pane, AgentState::Blocked);
        assert_eq!(ok(mux.agent_state(&pane)), AgentState::Blocked);
        mux.push_event(MuxEvent::AgentState {
            pane: pane.clone(),
            state: AgentState::Done,
        });
        mux.push_event(MuxEvent::PaneExited { pane: pane.clone() });
        let events = ok(mux.subscribe(Duration::from_millis(50)));
        assert_eq!(
            events,
            vec![
                MuxEvent::AgentState {
                    pane: pane.clone(),
                    state: AgentState::Done,
                },
                MuxEvent::PaneExited { pane },
            ]
        );
        assert!(ok(mux.subscribe(Duration::ZERO)).is_empty());
    }

    #[test]
    fn argv_and_env_are_recorded_verbatim() {
        let (mux, space, tab) = fixture();
        let argv = vec!["claude".to_string(), "--flag=x y".to_string()];
        let env = vec![
            ("SOME_TOKEN".to_string(), Some("s3cret".to_string())),
            ("NO_COLOR".to_string(), None),
        ];
        ok(mux.spawn(&space, "again", &argv, &env, Path::new("/tmp")));
        assert_eq!(
            mux.calls().last(),
            Some(&Call::Spawn(
                space,
                "again".to_string(),
                argv,
                env,
                "/tmp".into()
            ))
        );
        assert!(
            mux.calls()
                .iter()
                .any(|call| matches!(call, Call::Spawn(..)))
        );
        let _ = tab;
    }

    // ---- one test per verb, since the verbs are what callers build on ----

    #[test]
    fn spawn_puts_a_program_in_a_tab_of_the_space() {
        let (mux, space, tab) = fixture();
        assert_eq!(tab.title, "claude·T1");
        let tabs = ok(mux.list_tabs(&space));
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].root_pane, tab.root_pane);
        assert!(ok(mux.agent_state(&tab.root_pane)) == AgentState::Unknown);
    }

    #[test]
    fn a_host_that_cannot_type_without_submitting_says_so_twice() {
        // The flag and the act are the same fact said twice, as for every other
        // capability: a caller may plan from one and still hit the other.
        let mux = FakeMux::default().without_typing_unsubmitted();
        let space = ok(mux.create_space("shprd · repo · r1 · T1", Path::new("/tmp/repo")));
        let tab = ok(mux.spawn(
            &space.id,
            "claude·T1",
            &["claude".to_string()],
            &[],
            Path::new("/tmp/repo"),
        ));
        assert!(!mux.capabilities().type_without_submit);
        assert!(matches!(
            mux.write(&tab.root_pane, "half a line", false),
            Err(MuxError::Unsupported(_))
        ));
        ok(mux.write(&tab.root_pane, "a whole line", true));
    }

    #[test]
    fn write_with_and_without_submit_are_told_apart() {
        let (mux, _, tab) = fixture();
        ok(mux.write(&tab.root_pane, "hello", true));
        ok(mux.write(&tab.root_pane, "typing", false));
        let writes: Vec<(String, bool)> = mux
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Write(_, text, submit) => Some((text, submit)),
                _ => None,
            })
            .collect();
        assert_eq!(
            writes,
            vec![("hello".to_string(), true), ("typing".to_string(), false)]
        );
    }

    #[test]
    fn keys_are_pressed_in_order() {
        let (mux, _, tab) = fixture();
        ok(mux.keys(&tab.root_pane, &[Key::Enter, Key::Esc, Key::Char('y')]));
        assert_eq!(
            mux.calls().last(),
            Some(&Call::Keys(
                tab.root_pane.clone(),
                vec![Key::Enter, Key::Esc, Key::Char('y')]
            ))
        );
    }

    #[test]
    fn wait_answers_the_exit_a_test_scripted() {
        let (mux, _, tab) = fixture();
        mux.set_exited(&tab.root_pane, Some(3));
        let outcome = ok(mux.wait(&tab.root_pane, &Waited::Exit, Duration::from_secs(1)));
        assert_eq!(outcome, Outcome::exited(Some(3)));
        assert!(outcome.exited);
    }

    #[test]
    fn wait_for_output_matches_the_scripted_screen() {
        let (mux, _, tab) = fixture();
        mux.set_screen(&tab.root_pane, "building\ndone\n");
        let outcome = ok(mux.wait(
            &tab.root_pane,
            &Waited::Output("done".to_string()),
            Duration::from_millis(10),
        ));
        assert_eq!(outcome.output.as_deref(), Some("building\ndone\n"));
        assert!(!outcome.exited);
    }

    #[test]
    fn a_wait_that_matches_nothing_times_out_running() {
        let (mux, _, tab) = fixture();
        let outcome = ok(mux.wait(
            &tab.root_pane,
            &Waited::Output("never".to_string()),
            Duration::ZERO,
        ));
        assert_eq!(outcome, Outcome::running());
    }

    #[test]
    fn kill_ends_the_program_and_leaves_the_pane() {
        let (mux, _, tab) = fixture();
        ok(mux.kill(&tab.root_pane));
        assert!(
            ok(mux.wait(&tab.root_pane, &Waited::Exit, Duration::ZERO)).exited,
            "a killed program is gone"
        );
        // The pane still exists: a kill is not a close.
        assert!(ok(mux.agent_state(&tab.root_pane)) == AgentState::Done);
        assert_eq!(
            mux.take_calls()
                .iter()
                .filter(|call| matches!(call, Call::Kill(_)))
                .count(),
            1
        );
    }

    #[test]
    fn a_document_answers_the_handle_the_host_gave() {
        let (mux, space, _) = fixture();
        mux.set_doc_answer("block-7");
        assert_eq!(ok(mux.doc(&space, "graph", "{}")), "block-7");
    }

    #[test]
    fn exec_answers_the_scripted_output_and_code() {
        let (mux, _, _) = fixture();
        mux.set_exec_answer(Some(2), "boom\n");
        let outcome = ok(mux.exec(&["false".to_string()], Path::new("/tmp")));
        assert_eq!(outcome.exit_code, Some(2));
        assert_eq!(outcome.output.as_deref(), Some("boom\n"));
    }

    #[test]
    fn closing_a_space_takes_its_tabs_and_leaves_others_alone() {
        let mux = FakeMux::default();
        let one = ok(mux.create_space("one", Path::new("/tmp")));
        let two = ok(mux.create_space("two", Path::new("/tmp")));
        let tab_one = ok(mux.spawn(&one.id, "a", &[], &[], Path::new("/tmp")));
        let tab_two = ok(mux.spawn(&two.id, "b", &[], &[], Path::new("/tmp")));
        ok(mux.close_space(&one.id));
        assert!(ok(mux.find_space("one")).is_none());
        assert!(ok(mux.find_space("two")).is_some());
        assert!(mux.list_tabs(&one.id).is_err());
        // The other space's tab kept its pane.
        assert_eq!(ok(mux.list_tabs(&two.id)), vec![tab_two]);
        assert!(mux.read(&tab_one.root_pane, 1).is_err());
    }

    #[test]
    fn ensure_space_reuses_the_label_it_finds() {
        let mux = FakeMux::default();
        let first = ok(mux.ensure_space("shprd · repo", Path::new("/tmp")));
        let again = ok(mux.ensure_space("shprd · repo", Path::new("/tmp")));
        assert_eq!(first, again);
        assert_eq!(
            mux.calls()
                .iter()
                .filter(|call| matches!(call, Call::CreateSpace(..)))
                .count(),
            1
        );
    }

    #[test]
    fn a_renamed_space_is_found_by_its_mark_and_not_made_twice() {
        let mux = FakeMux::default();
        let (first, created) = ok(crate::ensure_marked_space(&mux, "repo", Path::new("/tmp")));
        assert!(created);
        mux.rename_space(&first.id, "my favourite place");
        let (again, created) = ok(crate::ensure_marked_space(&mux, "repo", Path::new("/tmp")));
        assert!(!created);
        assert_eq!(again.id, first.id);
        assert_eq!(ok(mux.list_spaces()).len(), 1, "no second space was made");
        let found = ok(crate::find_marked_space(&mux, "repo"));
        assert_eq!(found.map(|space| space.id), Some(first.id));
    }

    #[test]
    fn an_unmarked_space_is_found_by_its_old_name_once_and_then_marked() {
        let mux = FakeMux::default();
        let old = ok(mux.create_space("shprd · repo", Path::new("/tmp")));
        assert!(ok(mux.marked_space("shprd · repo")).is_none());
        let (found, created) = ok(crate::ensure_marked_space(&mux, "repo", Path::new("/tmp")));
        assert!(!created);
        assert_eq!(found.id, old.id);
        // Marked now: a rename no longer loses it.
        mux.rename_space(&old.id, "renamed");
        let marked = ok(mux.marked_space("shprd · repo"));
        assert_eq!(marked.map(|space| space.id), Some(old.id));
    }

    #[test]
    fn a_space_already_open_on_the_folder_is_the_repo_space_not_a_second_one() {
        let mux = FakeMux::default();
        // What the person's window held: a space for the folder, named after it.
        let old = mux.add_space("scratchpad", Path::new("/work/scratchpad"));
        let (found, created) = ok(crate::ensure_marked_space(
            &mux,
            "scratchpad",
            Path::new("/work/scratchpad"),
        ));
        assert!(!created, "reused, not created");
        assert_eq!(found.id, old);
        assert_eq!(found.name, "scratchpad");
        let spaces = ok(mux.list_spaces());
        assert_eq!(spaces.len(), 1, "one repo, one space: {spaces:?}");
        assert_eq!(spaces[0].name, "scratchpad");
        // And it is marked: a restart finds it by the mark.
        let marked = ok(mux.marked_space("shprd · scratchpad"));
        assert_eq!(marked.map(|space| space.id), Some(old));
    }

    #[test]
    fn a_space_the_host_shows_by_its_raw_id_or_no_name_gets_the_label() {
        for shown in ["", "space-1"] {
            let mux = FakeMux::default();
            let old = ok(mux.create_space("tmp-name", Path::new("/work/repo")));
            mux.rename_space(&old.id, shown);
            let (found, created) = ok(crate::ensure_marked_space(
                &mux,
                "repo",
                Path::new("/work/repo"),
            ));
            assert!(!created);
            assert_eq!(found.name, "repo", "shown as {shown:?}");
            assert_eq!(ok(mux.list_spaces())[0].name, "repo");
        }
    }

    #[test]
    fn a_name_the_person_chose_is_kept_and_another_folders_space_is_left_alone() {
        let mux = FakeMux::default();
        let (space, _) = ok(crate::ensure_marked_space(
            &mux,
            "repo",
            Path::new("/work/repo"),
        ));
        mux.rename_space(&space.id, "my favourite place");
        let (again, created) = ok(crate::ensure_marked_space(
            &mux,
            "repo",
            Path::new("/work/repo"),
        ));
        assert!(!created);
        assert_eq!(again.id, space.id);
        assert_eq!(ok(mux.list_spaces())[0].name, "my favourite place");
        // A space for another folder is never adopted.
        let other = mux.add_space("repo2", Path::new("/work/repo2"));
        let (third, created) = ok(crate::ensure_marked_space(
            &mux,
            "other",
            Path::new("/work/other"),
        ));
        assert!(created);
        assert_ne!(third.id, other);
    }

    #[test]
    fn a_space_with_no_terminals_keeps_its_mark() {
        // `without_starter_tab` is the default: the space holds nothing.
        let mux = FakeMux::default();
        let (space, _) = ok(crate::ensure_marked_space(&mux, "empty", Path::new("/tmp")));
        assert!(ok(mux.list_tabs(&space.id)).is_empty());
        mux.rename_space(&space.id, "renamed");
        let marked = ok(mux.marked_space("shprd · empty"));
        assert_eq!(marked.map(|found| found.id), Some(space.id));
    }

    #[test]
    fn a_new_repo_space_gets_the_bare_name_and_the_old_mark() {
        let mux = FakeMux::default();
        let (space, created) = ok(crate::ensure_marked_space(
            &mux,
            &crate::repo_space_name("jmanager"),
            Path::new("/work/jmanager"),
        ));
        assert!(created);
        assert_eq!(space.name, "jmanager");
        let marked = ok(mux.marked_space("shprd · jmanager"));
        assert_eq!(marked.map(|found| found.id), Some(space.id));
    }

    #[test]
    fn a_space_with_the_old_default_name_is_renamed_to_the_new_one() {
        let mux = FakeMux::default();
        // Marked by an earlier build: found by the mark, then renamed.
        let marked = ok(mux.create_space("shprd · jmanager", Path::new("/work/jmanager")));
        ok(mux.mark_space(&marked.id, "shprd · jmanager"));
        let (found, created) = ok(crate::ensure_marked_space(
            &mux,
            "jmanager",
            Path::new("/work/jmanager"),
        ));
        assert!(!created);
        assert_eq!(found.id, marked.id);
        assert_eq!(found.name, "jmanager");
        assert_eq!(ok(mux.list_spaces())[0].name, "jmanager");
    }

    #[test]
    fn an_unmarked_old_named_space_is_still_found_and_renamed() {
        let mux = FakeMux::default();
        let old = ok(mux.create_space("shprd · jmanager", Path::new("/elsewhere")));
        let found = ok(crate::find_marked_space(&mux, "jmanager"));
        assert_eq!(found.map(|space| space.id), Some(old.id.clone()));
        let (found, created) = ok(crate::ensure_marked_space(
            &mux,
            "jmanager",
            Path::new("/work/jmanager"),
        ));
        assert!(!created);
        assert_eq!(found.id, old.id);
        assert_eq!(found.name, "jmanager");
        assert!(ok(mux.marked_space("shprd · jmanager")).is_some());
    }

    #[test]
    fn a_person_chosen_name_on_a_marked_space_is_kept() {
        let mux = FakeMux::default();
        let marked = ok(mux.create_space("shprd · jmanager", Path::new("/work/jmanager")));
        ok(mux.mark_space(&marked.id, "shprd · jmanager"));
        mux.rename_space(&marked.id, "my own name");
        let (found, _) = ok(crate::ensure_marked_space(
            &mux,
            "jmanager",
            Path::new("/work/jmanager"),
        ));
        assert_eq!(found.name, "my own name");
    }

    // ---- capability degradation, one test per missing verb ----

    #[test]
    fn a_host_without_spawn_refuses_it_and_says_so() {
        let mut caps = Capabilities::all();
        caps.spawn = false;
        let mux = FakeMux::new(caps);
        let space = ok(mux.create_space("s", Path::new("/tmp")));
        let err = mux
            .spawn(&space.id, "t", &[], &[], Path::new("/tmp"))
            .err()
            .unwrap_or_else(|| panic!("a host without spawn must refuse"));
        assert!(matches!(err, MuxError::Unsupported("spawning a program")));
        assert_eq!(
            err.to_string(),
            "unsupported by this multiplexer: spawning a program"
        );
    }

    #[test]
    fn a_host_without_keys_says_what_it_lacks() {
        let mut caps = Capabilities::all();
        caps.keys = false;
        let mux = FakeMux::new(caps).with_starter_tab();
        let space = ok(mux.create_space("s", Path::new("/tmp")));
        let tab = ok(mux.list_tabs(&space.id)).remove(0);
        let err = mux
            .keys(&tab.root_pane, &[Key::Enter])
            .err()
            .unwrap_or_else(|| panic!("a host without keys must refuse"));
        assert!(matches!(err, MuxError::Unsupported("pressing keys")));
    }

    #[test]
    fn a_host_without_kill_says_what_it_lacks() {
        let mut caps = Capabilities::all();
        caps.kill = false;
        let mux = FakeMux::new(caps).with_starter_tab();
        let space = ok(mux.create_space("s", Path::new("/tmp")));
        let tab = ok(mux.list_tabs(&space.id)).remove(0);
        assert!(matches!(
            mux.kill(&tab.root_pane),
            Err(MuxError::Unsupported("killing a pane's program"))
        ));
    }

    #[test]
    fn a_host_without_doc_says_what_it_lacks() {
        let mut caps = Capabilities::all();
        caps.doc = false;
        let mux = FakeMux::new(caps);
        let space = ok(mux.create_space("s", Path::new("/tmp")));
        assert!(matches!(
            mux.doc(&space.id, "graph", "{}"),
            Err(MuxError::Unsupported("opening a document"))
        ));
    }

    #[test]
    fn a_host_without_exec_says_what_it_lacks() {
        let mut caps = Capabilities::all();
        caps.exec = false;
        let mux = FakeMux::new(caps);
        assert!(matches!(
            mux.exec(&["true".to_string()], Path::new("/tmp")),
            Err(MuxError::Unsupported("running a one-shot command"))
        ));
    }

    #[test]
    fn a_host_without_close_space_says_what_it_lacks() {
        let mux = FakeMux::default().without_close_space();
        let space = ok(mux.create_space("s", Path::new("/tmp")));
        assert!(!mux.caps().close_space);
        assert!(matches!(
            mux.close_space(&space.id),
            Err(MuxError::Unsupported("closing a space"))
        ));
        // And the space is still there, for the caller's tab-by-tab fallback.
        assert!(ok(mux.find_space("s")).is_some());
    }

    #[test]
    fn a_host_without_close_pane_says_what_it_lacks() {
        let mux = FakeMux::default().without_close_pane().with_starter_tab();
        let space = ok(mux.create_space("s", Path::new("/tmp")));
        let tab = ok(mux.list_tabs(&space.id)).remove(0);
        assert!(matches!(
            mux.close_pane(&tab.root_pane),
            Err(MuxError::Unsupported("closing a pane"))
        ));
    }

    #[test]
    fn a_host_without_splits_says_what_it_lacks() {
        let mux = FakeMux::default().without_split().with_starter_tab();
        let space = ok(mux.create_space("s", Path::new("/tmp")));
        let tab = ok(mux.list_tabs(&space.id)).remove(0);
        assert!(matches!(
            mux.split(&tab.root_pane, Direction::Down, 0.5, Path::new("/tmp")),
            Err(MuxError::Unsupported("splitting a pane"))
        ));
    }

    #[test]
    fn a_host_without_a_space_list_says_what_it_lacks() {
        let mut caps = Capabilities::all();
        caps.list_spaces = false;
        let mux = FakeMux::new(caps);
        assert!(matches!(
            mux.list_spaces(),
            Err(MuxError::Unsupported("listing spaces"))
        ));
    }

    #[test]
    fn a_forbidden_spawn_is_a_permission_the_person_can_grant() {
        let mux = FakeMux::default().forbidden_spawn("new-window needs the admin grant");
        let space = ok(mux.create_space("s", Path::new("/tmp")));
        let err = mux
            .spawn(&space.id, "t", &[], &[], Path::new("/tmp"))
            .err()
            .unwrap_or_else(|| panic!("a forbidden spawn must be refused"));
        assert!(matches!(err, MuxError::Forbidden { verb: "spawn", .. }));
        assert!(err.to_string().contains("admin grant"));
    }

    #[test]
    fn a_headless_agent_has_no_tab_and_stops_on_close() {
        let (mux, space, _) = fixture();
        let argv = vec!["agent".to_string()];
        let launch = AgentLaunch {
            space: &space,
            title: "claude·T1",
            argv: &argv,
            env: &[],
            cwd: Path::new("/r"),
            role: AgentRole::Worker,
            task: Some("T1"),
            program: "claude",
            parent: None,
        };
        let before = ok(mux.list_tabs(&space)).len();
        let handle = ok(mux.spawn_agent(&launch));
        assert_eq!(ok(mux.list_tabs(&space)).len(), before, "no tab was made");
        let agents = ok(mux.list_agents());
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].task.as_deref(), Some("T1"));
        assert_eq!(agents[0].tab.root_pane, handle.root_pane);
        ok(mux.read(&handle.root_pane, 5));
        ok(mux.close_tab(&handle.id));
        assert!(ok(mux.list_agents()).is_empty());
        assert!(mux.read(&handle.root_pane, 5).is_err());
    }

    #[test]
    fn the_default_wait_polls_a_host_that_has_none_of_its_own() {
        // `wait` is answered by the fake directly, but the *trait's* fallback is
        // what a host without the capability uses: this exercises it through a
        // fake whose scripted screen already holds the answer.
        let (mux, _, tab) = fixture();
        mux.set_screen(&tab.root_pane, "ready\n");
        let outcome = ok(crate::wait_by_polling(
            |lines| mux.read(&tab.root_pane, lines),
            || mux.exit_of(&tab.root_pane),
            &Waited::Output("ready".to_string()),
            Duration::from_millis(50),
        ));
        assert!(outcome.output.is_some());
    }

    #[test]
    fn scripted_call_failures_spend_their_count_and_then_clear() {
        let mux = FakeMux::default();
        mux.failing_call("list_agents", Some(2), "slow");
        assert!(mux.list_agents().is_err());
        assert!(mux.list_agents().is_err());
        assert!(mux.list_agents().is_ok());
        mux.failing_call("list_spaces", None, "down");
        assert!(mux.list_spaces().is_err());
        assert!(mux.list_spaces().is_err());
        mux.failing_call("list_coordinators", None, "down");
        assert!(mux.list_coordinators().is_err());
    }

    #[test]
    fn a_state_call_can_fail_for_one_pane_alone() {
        let mux = FakeMux::default().with_starter_tab();
        let pane = PaneId::new("p-broken");
        mux.failing_state_of(&pane, "terminal.get timed out");
        assert!(matches!(
            mux.agent_state(&pane),
            Err(MuxError::Command { .. })
        ));
    }
}
