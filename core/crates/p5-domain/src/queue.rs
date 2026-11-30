//! The job queue's rules, with nothing that runs: what a job is, which state
//! it may move to, and how a list of them is ordered and reordered. One worker
//! at a time, as the Node queue does - a console converts one game at a time
//! and two at once only makes both slower.

use serde_json::{json, Map, Value};
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Queued => "queued",
            Status::Running => "running",
            Status::Completed => "completed",
            Status::Failed => "failed",
            Status::Cancelled => "cancelled",
        }
    }

    pub fn is_finished(self) -> bool {
        matches!(self, Status::Completed | Status::Failed | Status::Cancelled)
    }

    /// Only a job that stopped badly can be tried again.
    pub fn can_retry(self) -> bool {
        matches!(self, Status::Failed | Status::Cancelled)
    }

    /// The order the UI lists jobs in: what is happening, what is waiting,
    /// then what is over.
    pub fn rank(self) -> u8 {
        match self {
            Status::Running => 0,
            Status::Queued => 1,
            Status::Completed => 2,
            Status::Failed => 3,
            Status::Cancelled => 4,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Job {
    pub id: String,
    /// Which queue it belongs to ("convert", "extract", "upload", "download").
    pub kind: String,
    /// What the UI shows as the job's name.
    pub title: String,
    pub status: Status,
    /// 0..=100, or none while nothing is known yet.
    pub progress: Option<u8>,
    pub stage: Option<String>,
    pub error: Option<String>,
    pub added_at: String,
    /// Whatever the runner needs; the UI only reads what it understands.
    pub request: Value,
    /// What the job said while it ran. A listing only says how long it is;
    /// the one-job route carries it, as the Node queue does.
    pub log: String,
}

/// How much of a job's log is kept. The end is what matters, so that is the
/// end that is kept.
pub const MAX_LOG: usize = 200_000;

impl Job {
    pub fn new(kind: &str, title: &str, request: Value, id: String, added_at: String) -> Self {
        Self {
            id,
            kind: kind.to_string(),
            title: title.to_string(),
            status: Status::Queued,
            progress: None,
            stage: None,
            error: None,
            added_at,
            request,
            log: String::new(),
        }
    }

    /// One line of what the job is doing.
    pub fn say(&mut self, line: &str) {
        self.log.push_str(line);
        if !line.ends_with('\n') {
            self.log.push('\n');
        }
        if self.log.len() > MAX_LOG {
            self.log = self.log.split_off(self.log.len() - MAX_LOG);
        }
    }

    /// The shape the web UI reads.
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("id".into(), json!(self.id));
        object.insert("type".into(), json!(self.kind));
        object.insert("title".into(), json!(self.title));
        object.insert("status".into(), json!(self.status.as_str()));
        object.insert("progress".into(), json!(self.progress));
        object.insert("stage".into(), json!(self.stage));
        object.insert("error".into(), json!(self.error));
        object.insert("added_at".into(), json!(self.added_at));
        object.insert("request".into(), self.request.clone());
        // The queue page uses this to decide whether to offer "Show log", and
        // the id is what its per-job route is called with.
        object.insert("log_size".into(), json!(self.log.len()));
        object.insert("job_id".into(), json!(self.id));
        Value::Object(object)
    }
}

/// Where a job should go when the user nudges it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Top,
    Bottom,
}

impl Direction {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "up" => Some(Direction::Up),
            "down" => Some(Direction::Down),
            "top" => Some(Direction::Top),
            "bottom" => Some(Direction::Bottom),
            _ => None,
        }
    }
}

/// The list of jobs and whether work is paused. Nothing in here starts a job;
/// the runner asks `next_queued` and reports back.
#[derive(Debug, Default)]
pub struct Queue {
    pub jobs: VecDeque<Job>,
    pub paused: bool,
}

impl Queue {
    pub fn add(&mut self, job: Job) -> String {
        let id = job.id.clone();
        self.jobs.push_back(job);
        id
    }

    pub fn get(&self, id: &str) -> Option<&Job> {
        self.jobs.iter().find(|job| job.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Job> {
        self.jobs.iter_mut().find(|job| job.id == id)
    }

    /// The job a worker should pick up: the first waiting one, unless work is
    /// paused or something is already running.
    pub fn next_queued(&self) -> Option<&Job> {
        if self.paused || self.jobs.iter().any(|job| job.status == Status::Running) {
            return None;
        }
        self.jobs.iter().find(|job| job.status == Status::Queued)
    }

    /// Removes a job. A running one is cancelled instead, because the work has
    /// to be stopped before the entry can go.
    pub fn remove(&mut self, id: &str) -> Option<Status> {
        let status = self.get(id)?.status;
        if status == Status::Running {
            if let Some(job) = self.get_mut(id) {
                job.status = Status::Cancelled;
            }
            return Some(Status::Cancelled);
        }
        self.jobs.retain(|job| job.id != id);
        Some(status)
    }

    /// Puts a finished job back in the line, with its progress wiped.
    pub fn retry(&mut self, id: &str) -> bool {
        match self.get_mut(id) {
            Some(job) if job.status.can_retry() => {
                job.status = Status::Queued;
                job.progress = None;
                job.stage = None;
                job.error = None;
                true
            }
            _ => false,
        }
    }

    /// Moves a waiting job in the line. A running or finished job stays put:
    /// the order only means anything for what has not started.
    pub fn move_job(&mut self, id: &str, direction: Direction) -> bool {
        let Some(index) = self.jobs.iter().position(|job| job.id == id) else {
            return false;
        };
        if self.jobs[index].status != Status::Queued {
            return false;
        }
        let target = match direction {
            Direction::Up => index.saturating_sub(1),
            Direction::Down => (index + 1).min(self.jobs.len() - 1),
            Direction::Top => 0,
            Direction::Bottom => self.jobs.len() - 1,
        };
        if target == index {
            return false;
        }
        let Some(job) = self.jobs.remove(index) else {
            return false;
        };
        self.jobs.insert(target, job);
        true
    }

    /// Everything that is over leaves the list; what runs or waits stays.
    pub fn clear_finished(&mut self) -> usize {
        let before = self.jobs.len();
        self.jobs.retain(|job| !job.status.is_finished());
        before - self.jobs.len()
    }

    /// Everything but what is running right now.
    pub fn clear(&mut self) -> usize {
        let before = self.jobs.len();
        self.jobs.retain(|job| job.status == Status::Running);
        before - self.jobs.len()
    }

    /// The jobs in the order the UI shows them: what is happening, then what
    /// waits, then what is over - and within that, the newest first. Two jobs
    /// added in the same second fall back on which was added later, so the
    /// order never depends on how fast the clock ticks.
    pub fn ordered(&self) -> Vec<&Job> {
        let mut jobs: Vec<(usize, &Job)> = self.jobs.iter().enumerate().collect();
        jobs.sort_by(|(a_index, a), (b_index, b)| {
            a.status
                .rank()
                .cmp(&b.status.rank())
                .then_with(|| b.added_at.cmp(&a.added_at))
                .then_with(|| b_index.cmp(a_index))
        });
        jobs.into_iter().map(|(_, job)| job).collect()
    }

    pub fn snapshot(&self) -> Value {
        json!({
            "paused": self.paused,
            "items": self.ordered().iter().map(|job| job.to_json()).collect::<Vec<_>>(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: &str, kind: &str, added_at: &str) -> Job {
        Job::new(kind, id, json!({}), id.to_string(), added_at.to_string())
    }

    #[test]
    fn one_job_runs_at_a_time_and_pausing_stops_the_next_one() {
        let mut queue = Queue::default();
        queue.add(job("a", "convert", "2026-01-01T00:00:00Z"));
        queue.add(job("b", "convert", "2026-01-01T00:01:00Z"));
        assert_eq!(queue.next_queued().map(|j| j.id.as_str()), Some("a"));

        queue.get_mut("a").unwrap().status = Status::Running;
        assert!(
            queue.next_queued().is_none(),
            "nothing else starts while one runs"
        );

        queue.get_mut("a").unwrap().status = Status::Completed;
        assert_eq!(queue.next_queued().map(|j| j.id.as_str()), Some("b"));

        queue.paused = true;
        assert!(queue.next_queued().is_none(), "paused means paused");
    }

    #[test]
    fn removing_a_running_job_cancels_it_instead_of_dropping_the_entry() {
        let mut queue = Queue::default();
        queue.add(job("a", "convert", "2026-01-01T00:00:00Z"));
        queue.get_mut("a").unwrap().status = Status::Running;
        assert_eq!(queue.remove("a"), Some(Status::Cancelled));
        assert_eq!(queue.get("a").map(|j| j.status), Some(Status::Cancelled));

        // A waiting one simply goes.
        queue.add(job("b", "convert", "2026-01-01T00:01:00Z"));
        assert_eq!(queue.remove("b"), Some(Status::Queued));
        assert!(queue.get("b").is_none());
        assert_eq!(queue.remove("nothing"), None);
    }

    #[test]
    fn only_a_job_that_stopped_badly_can_be_tried_again() {
        let mut queue = Queue::default();
        queue.add(job("a", "convert", "2026-01-01T00:00:00Z"));
        let a = queue.get_mut("a").unwrap();
        a.status = Status::Failed;
        a.error = Some("the console went to sleep".into());
        a.progress = Some(40);
        assert!(queue.retry("a"));
        let a = queue.get("a").unwrap();
        assert_eq!(a.status, Status::Queued);
        assert_eq!(a.error, None, "a retry starts clean");
        assert_eq!(a.progress, None);

        queue.get_mut("a").unwrap().status = Status::Completed;
        assert!(!queue.retry("a"), "a job that worked is not retried");
    }

    #[test]
    fn a_waiting_job_can_be_nudged_and_a_running_one_cannot() {
        let mut queue = Queue::default();
        for (index, id) in ["a", "b", "c"].iter().enumerate() {
            queue.add(job(id, "convert", &format!("2026-01-01T00:0{index}:00Z")));
        }
        assert!(queue.move_job("c", Direction::Top));
        assert_eq!(
            queue.jobs.iter().map(|j| j.id.as_str()).collect::<Vec<_>>(),
            vec!["c", "a", "b"]
        );
        assert!(queue.move_job("c", Direction::Down));
        assert_eq!(
            queue.jobs.iter().map(|j| j.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "c", "b"]
        );
        assert!(!queue.move_job("a", Direction::Up), "already first");

        queue.get_mut("a").unwrap().status = Status::Running;
        assert!(
            !queue.move_job("a", Direction::Bottom),
            "the order is for what has not started"
        );
    }

    #[test]
    fn clearing_leaves_what_is_still_happening() {
        let mut queue = Queue::default();
        for id in ["done", "failed", "running", "waiting"] {
            queue.add(job(id, "convert", "2026-01-01T00:00:00Z"));
        }
        queue.get_mut("done").unwrap().status = Status::Completed;
        queue.get_mut("failed").unwrap().status = Status::Failed;
        queue.get_mut("running").unwrap().status = Status::Running;

        assert_eq!(queue.clear_finished(), 2);
        assert_eq!(queue.jobs.len(), 2);
        assert_eq!(queue.clear(), 1, "the waiting one goes, the running one stays");
        assert_eq!(
            queue.jobs.iter().map(|j| j.id.as_str()).collect::<Vec<_>>(),
            vec!["running"]
        );
    }

    #[test]
    fn two_jobs_added_in_the_same_second_keep_the_later_one_first() {
        let mut queue = Queue::default();
        queue.add(job("first", "convert", "2026-01-01T00:00:00Z"));
        queue.add(job("second", "convert", "2026-01-01T00:00:00Z"));
        let order: Vec<&str> = queue.ordered().iter().map(|j| j.id.as_str()).collect();
        assert_eq!(order, vec!["second", "first"]);
    }

    #[test]
    fn the_list_shows_what_is_happening_first_then_the_newest() {
        let mut queue = Queue::default();
        queue.add(job("old", "convert", "2026-01-01T00:00:00Z"));
        queue.add(job("new", "convert", "2026-01-02T00:00:00Z"));
        queue.add(job("running", "convert", "2025-12-31T00:00:00Z"));
        queue.get_mut("running").unwrap().status = Status::Running;
        let order: Vec<&str> = queue.ordered().iter().map(|j| j.id.as_str()).collect();
        assert_eq!(order, vec!["running", "new", "old"]);

        let snapshot = queue.snapshot();
        assert_eq!(snapshot["paused"], json!(false));
        assert_eq!(snapshot["items"][0]["id"], json!("running"));
        assert_eq!(snapshot["items"][0]["type"], json!("convert"));
    }

    #[test]
    fn a_direction_is_one_of_four_words() {
        assert_eq!(Direction::parse("top"), Some(Direction::Top));
        assert_eq!(Direction::parse("sideways"), None);
    }
}

#[cfg(test)]
mod log_tests {
    use super::*;

    #[test]
    fn a_jobs_log_keeps_its_end_and_is_only_measured_in_a_listing() {
        let mut job = Job::new("extract", "a.zip", json!({}), "extract-1".into(), "now".into());
        job.say("starting");
        job.say("7z: 50%\n");
        assert_eq!(job.log, "starting\n7z: 50%\n");
        job.say(&"x".repeat(MAX_LOG));
        assert_eq!(job.log.len(), MAX_LOG);

        let shown = job.to_json();
        assert_eq!(shown["log_size"], json!(MAX_LOG));
        assert_eq!(shown["job_id"], json!("extract-1"));
        assert!(shown.get("log").is_none());
    }
}
