//! The question before a start that needs the operator (ARCHITECTURE 9.5): the
//! whole plan, then `y`. An accepted plan starts exactly as it is here.

use beadmux_core::delegate::RunMode;
use beadmux_core::start::{Preview, WorkflowPreview};
use crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::text::Line;

use crate::tui::app::delegate::{PAGE_LINES, TEXT_MARGIN, clean_lines, wrapped};
use crate::tui::fields::scroll_key;
use crate::tui::start::{Order, Timing};

/// The rows below the text: an empty row and the question, or the number of
/// hidden rows. Each text can use two rows.
const QUESTION_ROWS: u16 = 3;

/// A text that the operator reads to its end before the answer.
#[derive(Debug, Clone)]
pub struct Reader {
    lines: Vec<String>,
    /// The first visible row of the wrapped text.
    pub scroll: usize,
}

impl Reader {
    pub fn new(text: &str) -> Self {
        Self {
            lines: clean_lines(text),
            scroll: 0,
        }
    }

    /// The rows of the wrapped text on the screen `screen`.
    pub fn rows(&self, screen: Rect) -> Vec<Line<'static>> {
        wrapped(&self.lines, screen)
    }

    /// The rows of the text that are visible at the same time.
    pub fn page(screen: Rect) -> usize {
        let rows = screen.height.saturating_sub(TEXT_MARGIN + QUESTION_ROWS);
        usize::from(rows.max(1))
    }

    /// The largest scroll position: the end of the text is visible.
    pub fn last(&self, screen: Rect) -> usize {
        self.rows(screen).len().saturating_sub(Self::page(screen))
    }

    /// True when the end of the text is visible.
    pub fn at_end(&self, screen: Rect) -> bool {
        self.scroll >= self.last(screen)
    }

    /// A scroll key.
    pub fn on_key(&mut self, code: KeyCode, screen: Rect) {
        if let Some(scroll) = scroll_key(code, self.scroll, PAGE_LINES, self.last(screen)) {
            self.scroll = scroll;
        }
    }
}

/// The plan of a start with its question. `y` starts exactly `plan`, and only
/// when the end of the text is visible.
#[derive(Debug, Clone)]
pub struct StartQuestion {
    pub order: Box<Order>,
    pub plan: Box<Preview>,
    pub text: Reader,
}

impl StartQuestion {
    pub(super) fn new(order: Box<Order>, plan: Box<Preview>) -> Self {
        let text = match plan.as_ref() {
            Preview::Workflow(workflow) => workflow_text(workflow, &plan, order.timing),
            Preview::Coordinated(run) => run.summary.clone(),
            Preview::Agent(_) => plan.finish().lines().join("\n"),
        };
        Self {
            text: Reader::new(&text),
            order,
            plan,
        }
    }

    /// True for a plan that uses no bead, no agent and no service.
    pub fn is_simulation(&self) -> bool {
        matches!(self.plan.as_ref(), Preview::Workflow(plan) if plan.is_simulation)
    }

    /// True when the yes permits the run to write to a remote service.
    pub fn permits(&self) -> bool {
        match self.plan.as_ref() {
            Preview::Workflow(plan) => {
                plan.publishing.is_some() && self.order.timing == Timing::Now
            }
            Preview::Coordinated(plan) => plan.publishes(),
            Preview::Agent(_) => false,
        }
    }

    pub fn title(&self) -> &'static str {
        match self.plan.as_ref() {
            _ if self.is_simulation() => " SIMULATION ",
            _ if self.order.timing == Timing::Queue => " REAL WORK in the queue ",
            Preview::Coordinated(plan) => match plan.new.mode {
                RunMode::Plan => " REAL WORK: start a plan run ",
                RunMode::Implement => " REAL WORK: start an implement run ",
                RunMode::Deliver => " REAL WORK: start a deliver run ",
            },
            Preview::Workflow(_) | Preview::Agent(_) => " REAL WORK ",
        }
    }

    pub fn question(&self) -> &'static str {
        match self.plan.as_ref() {
            _ if self.is_simulation() => "Simulate this plan? No real work starts.",
            _ if self.order.timing == Timing::Queue => "Add this real work to the queue?",
            Preview::Coordinated(plan) => plan.question(),
            _ if self.permits() => "Start this real work and permit this publishing?",
            _ => "Start this real work?",
        }
    }

    /// The hint of `y`.
    pub fn yes_hint(&self) -> &'static str {
        match self.order.timing {
            _ if self.is_simulation() => "simulate this plan",
            Timing::Queue => "add to the queue",
            Timing::Now if self.permits() => "start and authorize",
            Timing::Now => "start the real work",
        }
    }
}

/// The plan of a workflow, for a start now or for the queue.
pub fn workflow_text(workflow: &WorkflowPreview, plan: &Preview, timing: Timing) -> String {
    let start = &workflow.start;
    let what = match workflow.is_simulation {
        true => "Simulation: no bead, no agent and no service changes.",
        false => "Real work: agents and commands run on this project.",
    };
    let mut lines = vec![
        what.to_owned(),
        format!("Workflow: {}", start.course().name),
    ];
    let inputs = start.inputs().iter();
    lines.extend(inputs.map(|(fact, value)| format!("  {fact}: {value}")));
    lines.extend(plan.finish().lines());
    if timing == Timing::Queue {
        lines.push("Start: when an agent slot is free.".to_owned());
        if workflow.publishing.is_some() {
            let text = "This yes permits no publishing. The entry waits until you permit its plan: \
                        Q, then a.";
            lines.push(text.to_owned());
        }
    }
    lines.join("\n")
}
