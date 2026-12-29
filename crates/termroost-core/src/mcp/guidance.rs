//! What agents are told about Terminal Rooster when they connect: what its
//! tools are for, and, if the user chose so in Settings, when to use them
//! without being asked. The MCP server asks the app which ([`super::Tool::Guidance`])
//! once per agent, so a change reaches agents started after it.

use std::time::Duration;

use serde_json::Value;

use super::ToolResult;

/// How long the MCP server waits to hear which one before it takes
/// [`Guidance::Plain`]: the agent waits for it to start.
pub(crate) const WAIT: Duration = Duration::from_secs(3);

/// How much agents are told.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Guidance {
    /// What the tools are for; the user asks for them to be used.
    #[default]
    Plain,
    /// That too, and when to use them on their own.
    Instructive,
}

/// Told to every agent.
const ABOUT: &str = "Terminal Rooster is the app whose terminals you may be running in. It groups terminals into \
                     sessions, each working in one folder of a project; a git worktree's sessions work in its \
                     folder. Remove a worktree with remove_worktree rather than with git, so its sessions close \
                     with it. It has an editor too: open_file shows the user a file there. Each project has a task \
                     list the user keeps: list_tasks reads it, add_task adds to it, check_task checks a task off, \
                     and remove_task takes one off. It draws a map of a project's code too, which the user may \
                     know better than the code itself: show_on_code_map shows them where something happens, step \
                     by step, when they ask where something is or how it works. search_code_map finds things on \
                     it, read_code_map says what uses something, and link_code adds a connection that the code \
                     itself doesn't show, such as an HTTP request and its handler.";

/// Told to agents of [`Guidance::Instructive`], before [`WHEN`].
const ON_YOUR_OWN: &str = "The user has asked, in Terminal Rooster's settings, for you to use these tools on your \
                           own as you work, without waiting to be asked. Say in a few words what you did with them.";

/// When to use a tool on one's own, by its name: in the instructions, and
/// after the tool's own description.
const WHEN: [(&str, &str); 8] = [
    (
        super::tools::OPEN_FILE,
        "When you tell the user about a particular place in a file, such as where a bug is or the change to look \
         at, also open it there with open_file. Open the one place that matters most, not every file you mention.",
    ),
    (
        super::tools::OPEN_WORKTREE_SESSION,
        "When you start a sub-agent that works in a git worktree, open a session in that worktree with \
         open_worktree_session right away, so the user can follow it.",
    ),
    (
        super::tools::REMOVE_WORKTREE,
        "When you have merged a worktree's branch and the work there is done, remove the worktree with \
         remove_worktree, unless the user wants it kept. If your own session works in it, do this last: you stop \
         with it.",
    ),
    (
        super::tools::ADD_TASK,
        "When the user asks to be reminded of something, or you come across work outside the task at hand that \
         shouldn't be lost, such as a bug elsewhere or a follow-up, add it with add_task.",
    ),
    (
        super::tools::CHECK_TASK,
        "When you finish the work a task on the project's task list is for, check it off with check_task; \
         list_tasks gives its id.",
    ),
    (
        super::tools::SHOW_ON_CODE_MAP,
        "When the user asks where something happens or how something works, show them with show_on_code_map as \
         well as answering in words. If it can't show them, answer in words only.",
    ),
    (
        super::tools::LINK_CODE,
        "When you write or find code that reaches other code in a way the code doesn't show, such as an HTTP \
         request and its handler or a message and what takes it, add the connection with link_code.",
    ),
    (
        super::tools::READ_CODE_MAP,
        "Before you change a function that other code may use, read_code_map can tell you what uses it.",
    ),
];

/// What the app answers [`super::Tool::Guidance`] with, for [`Guidance::Instructive`].
const INSTRUCTIVE: &str = "instructive";

impl Guidance {
    /// The guidance for whether the user asked for agents to use the tools on their own.
    pub fn new(instructive: bool) -> Guidance {
        if instructive { Guidance::Instructive } else { Guidance::Plain }
    }

    /// The app's answer to [`super::Tool::Guidance`].
    pub fn answer(self) -> ToolResult {
        ToolResult::ok(match self {
            Guidance::Plain => "plain",
            Guidance::Instructive => INSTRUCTIVE,
        })
    }

    /// Read from the app's answer to [`super::Tool::Guidance`]. One it couldn't
    /// give (it isn't running, its MCP server is off) is the plain one.
    pub(crate) fn of_answer(answer: &ToolResult) -> Guidance {
        Guidance::new(!answer.is_error && answer.text == INSTRUCTIVE)
    }

    /// What `initialize` tells the agent.
    pub(crate) fn instructions(self) -> String {
        match self {
            Guidance::Plain => ABOUT.to_owned(),
            Guidance::Instructive => {
                let rules: Vec<String> = WHEN.iter().map(|(_, when)| format!("- {when}")).collect();
                format!("{ABOUT}\n\n{ON_YOUR_OWN}\n{}", rules.join("\n"))
            }
        }
    }

    /// The tools as `tools/list` gives them: some say when to use them,
    /// for agents that don't read the instructions.
    pub(crate) fn tools(self) -> Value {
        let mut tools = super::tools::list();
        if self == Guidance::Instructive {
            for tool in tools.as_array_mut().into_iter().flatten() {
                let Some((_, when)) = WHEN.iter().find(|(name, _)| tool["name"] == *name) else { continue };
                if let Some(Value::String(description)) = tool.get_mut("description") {
                    description.push(' ');
                    description.push_str(when);
                }
            }
        }
        tools
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::Tool;

    #[test]
    fn plain_is_as_it_was() {
        assert_eq!(Guidance::Plain.instructions(), ABOUT);
        assert_eq!(Guidance::Plain.tools(), super::super::tools::list());
    }

    #[test]
    fn instructive_says_when() {
        let told = Guidance::Instructive.instructions();
        assert!(told.starts_with(ABOUT) && told.contains(ON_YOUR_OWN), "{told}");
        assert_eq!(told.lines().filter(|l| l.starts_with("- ")).count(), WHEN.len());

        let tools = Guidance::Instructive.tools();
        let plain = Guidance::Plain.tools();
        let names: Vec<&str> = tools.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        for (name, when) in WHEN {
            assert!(names.contains(&name), "{name} is a tool");
            let i = names.iter().position(|n| *n == name).unwrap();
            let described = tools[i]["description"].as_str().unwrap();
            assert_eq!(described, format!("{} {when}", plain[i]["description"].as_str().unwrap()));
        }
        let list = &names[..];
        assert_eq!(tools[list.iter().position(|n| *n == "list_sessions").unwrap()], plain[0], "the others as they are");
    }

    #[test]
    fn the_answer_comes_across() {
        for guidance in [Guidance::Plain, Guidance::Instructive] {
            let across: ToolResult = serde_json::from_str(&serde_json::to_string(&guidance.answer()).unwrap()).unwrap();
            assert_eq!(Guidance::of_answer(&across), guidance);
        }
        assert_eq!(Guidance::of_answer(&ToolResult::error(INSTRUCTIVE)), Guidance::Plain, "no answer is plain");
        let call: Tool = serde_json::from_str(&serde_json::to_string(&Tool::Guidance).unwrap()).unwrap();
        assert_eq!(call, Tool::Guidance);
    }
}
