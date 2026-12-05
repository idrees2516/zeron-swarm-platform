-- Settings → Swarm: the swarm orchestration dashboard. Create a task and a
-- main agent plans it, a coordinator dispatches one worker per step (recon
-- with live web + code search, implementation, tests, sandbox verification,
-- review, integration), and everything streams here live.

local ds = require("@ds")
local search = require("@app/screens/settings/search")
local swarm = require("@account/swarm")

local M = {}

M.ID = "swarm"
M.TITLE = "Swarm"

M.TERMS = ui.t("settings.swarm.terms")
M.ROWS = {
	{ key = "create", title = ui.t("settings.swarm.create.label"), terms = ui.t("settings.swarm.create.terms") },
	{ key = "tasks", title = ui.t("settings.swarm.tasks.title"), terms = ui.t("settings.swarm.tasks.terms") },
	{ key = "board", title = ui.t("settings.swarm.board.title"), terms = ui.t("settings.swarm.board.terms") },
}

search.index(M.ID, ui.t("settings.swarm.title"), M.TERMS, M.ROWS)

local POLICIES = { "quality", "balanced", "latency", "cost" }
local policy_choice = ui.state("swarm_policy", "balanced")
local mode_choice = ui.state("swarm_mode", "narrative")
local prompt_draft = ui.state("swarm_prompt", "")
local creating = ui.state("swarm_creating", false)
local create_error = ui.state("swarm_error", nil :: string?)

local function row(key: string, props: any): Node
	return search.anchor(key, ds.Settings.Row(props))
end

local function fact(text: () -> string): Node
	return ui.text {
		text,
		text_size = "$font.size.md",
		line_height = "$font.line.md",
		color = "$text.secondary",
		tabular = true,
	}
end

local function label(text: () -> string): Node
	return ui.text {
		text,
		text_size = "$font.size.sm",
		line_height = "$font.line.sm",
		color = "$text.secondary",
	}
end

local function status_text(status: string): string
	local key = `settings.swarm.status.{status}`
	local shaped = ui.t(key):get()
	return if shaped ~= key then shaped else status
end

local function cycle_policy()
	local current = policy_choice:peek()
	for i, p in POLICIES do
		if p == current then
			policy_choice:set(POLICIES[if i == #POLICIES then 1 else i + 1])
			return
		end
	end
	policy_choice:set("balanced")
end

local function cycle_mode()
	mode_choice:set(if mode_choice:peek() == "narrative" then "llm" else "narrative")
end

local function submit()
	local prompt = prompt_draft:peek()
	if prompt == "" then
		return
	end
	creating:set(true)
	create_error:set(nil)
	swarm.create(prompt, mode_choice:peek(), policy_choice:peek()):after(function(ok: any, err: any)
		creating:set(false)
		if err ~= nil and err ~= false then
			create_error:set(if type(err) == "string" then err else ui.t("settings.swarm.create.failed"):get())
		elseif ok then
			prompt_draft:set("")
		end
	end)
end

-- The task list, as a computed so ui.each can track it.
local tasks_list = ui.computed(function(): { swarm.Task }
	return swarm.tasks:get()
end)

-- The open board, as a 0-or-1 list the same way.
local open_boards = ui.computed(function(): { swarm.Detail }
	local board = swarm.board:get()
	if board == nil then
		return {}
	end
	return { board :: swarm.Detail }
end)

local TaskRow = ui.component(function(props: { task: State<swarm.Task> }): Node
	local task = props.task
	local open = ui.computed(function(): boolean
		local board = swarm.board:get()
		return board ~= nil and (board :: swarm.Detail).task.id == task:get().id
	end)
	return ui.row {
		role = "button",
		on_click = function()
			if open:peek() then
				swarm.close()
			else
				swarm.open(task:peek().id)
			end
		end,
		px = "$space.3",
		py = "$space.2",
		gap = "$space.3",
		align = "center",
		w_full = true,
		ui.column {
			gap = "$space.tight",
			shrink = true,
			ui.text {
				function(): string
					return task:get().prompt
				end,
				text_size = "$font.size.md",
				line_height = "$font.line.md",
				weight = "$font.weight.medium",
				truncate = true,
			},
			label(function(): string
				local t = task:get()
				return `{status_text(t.status)} · {t.stepsDone}/{t.stepCount} · {t.mode}/{t.policy} · {t.progress}%`
			end),
		},
		ui.row {
			shrink = false,
			justify = "end",
			ds.ProgressBar {
				value = function(): number
					return task:get().progress / 100
				end,
				w = 64,
			},
		},
	}
end)

local Board = ui.component(function(props: { board: State<swarm.Detail> }): Node
	-- The component re-renders whenever the board changes, so plain reads
	-- below are refreshed on every event.
	local detail = props.board:get()
	local task = detail.task
	local function agent_line(agent: swarm.Agent): string
		local name = if agent.parentId then `  {agent.name}` else agent.name
		return `{name} ({agent.role}, layer {agent.layer}) — {status_text(agent.status)} · {agent.cursor}/{agent.actionCount}`
	end
	local function artifact_line(artifact: swarm.Artifact): string
		local mark = if artifact.verified == "passed" then "✓" elseif artifact.verified == "failed" then "✗" else "•"
		return `{mark} {artifact.path} ({artifact.language})`
	end
	local function event_line(event: swarm.SwarmEvent): string
		local detail_text = ""
		if event.kind == "agent.log" or event.kind == "agent.activity" then
			detail_text = if type(event.payload.text) == "string" then event.payload.text else ""
		elseif event.kind == "agent.llm" then
			detail_text = if type(event.payload.reply) == "string" then event.payload.reply else ""
		elseif event.kind == "agent.progress" then
			detail_text = `{event.payload.pct}%`
		elseif event.kind == "agent.verify" then
			detail_text = if event.payload.passed == true
				then ui.t("settings.swarm.board.passed"):get()
				else ui.t("settings.swarm.board.failed"):get()
		elseif event.kind == "tool.results" then
			detail_text = `web {event.payload.webHits} · code {event.payload.codeHits}`
		end
		local who = if event.agentId then string.match(event.agentId, ":([^:]+)$") or event.agentId else ""
		local said = if detail_text ~= "" then ` — {detail_text}` else ""
		return `[{who}] {event.kind}{said}`
	end
	local events_newest_first: { swarm.SwarmEvent } = {}
	for i = #detail.events, 1, -1 do
		table.insert(events_newest_first, detail.events[i])
	end
	return ui.column {
		gap = "$space.3",
		w_full = true,
		ui.row {
			justify = "space-between",
			align = "center",
			w_full = true,
			ui.column {
				gap = "$space.tight",
				shrink = true,
				ui.text {
					task.prompt,
					text_size = "$font.size.md",
					line_height = "$font.line.md",
					weight = "$font.weight.medium",
					truncate = true,
				},
				label(function(): string
					local now = props.board:get().task
					return `{status_text(now.status)} · {now.stepsDone}/{now.stepCount} · {now.progress}%`
				end),
			},
			ui.row {
				gap = "$space.2",
				align = "center",
				shrink = false,
				if task.status == "paused"
					then ds.Button {
						ui.t("settings.swarm.board.resume"),
						tone = "secondary",
						size = "sm",
						on_click = function()
							swarm.resume(task.id)
						end,
					}
					else ds.Button {
						ui.t("settings.swarm.board.pause"),
						tone = "secondary",
						size = "sm",
						on_click = function()
							swarm.pause(task.id)
						end,
					},
				ds.Button {
					ui.t("settings.swarm.board.cancel"),
					tone = "danger",
					size = "sm",
					on_click = function()
						swarm.cancel(task.id)
					end,
				},
				ds.Button {
					ui.t("settings.swarm.board.close"),
					tone = "ghost",
					size = "sm",
					on_click = function()
						swarm.close()
					end,
				},
			},
		},
		ui.show(function(): boolean
			local t = props.board:get().task
			return t.summary ~= "" or t.error ~= ""
		end, label(function(): string
			local t = props.board:get().task
			return if t.error ~= "" then t.error else t.summary
		end)),
		ui.column {
			gap = "$space.tight",
			w_full = true,
			ui.each(detail.steps, function(step: swarm.Step): Node
				return ui.row {
					px = "$space.3",
					py = "$space.tight",
					gap = "$space.2",
					align = "start",
					w_full = true,
					ui.text {
						function(): string
							return `{step.idx + 1}. {step.title}`
						end,
						text_size = "$font.size.sm",
						line_height = "$font.line.sm",
						weight = if step.status == "active" then "$font.weight.medium" else "$font.weight.regular",
						grow = true,
					},
					label(function(): string
						return status_text(step.status)
					end),
				}
			end),
		},
		ui.column {
			gap = "$space.tight",
			w_full = true,
			label(function(): string
				return ui.t("settings.swarm.board.agents"):get()
			end),
			ui.each(detail.agents, function(agent: swarm.Agent): Node
				return ui.text {
					function(): string
						return agent_line(agent)
					end,
					text_size = "$font.size.sm",
					line_height = "$font.line.sm",
					color = "$text.secondary",
					truncate = true,
				}
			end),
		},
		ui.show(function(): boolean
			return #props.board:get().artifacts > 0
		end, ui.column {
			gap = "$space.tight",
			w_full = true,
			label(function(): string
				return ui.t("settings.swarm.board.artifacts"):get()
			end),
			ui.each(detail.artifacts, function(artifact: swarm.Artifact): Node
				return ui.text {
					function(): string
						return artifact_line(artifact)
					end,
					text_size = "$font.size.sm",
					line_height = "$font.line.sm",
					color = "$text.secondary",
					truncate = true,
				}
			end),
		}),
		ui.column {
			gap = "$space.tight",
			w_full = true,
			label(function(): string
				return ui.t("settings.swarm.board.events"):get()
			end),
			ui.each(events_newest_first, function(event: swarm.SwarmEvent): Node
				return ui.text {
					function(): string
						return event_line(event)
					end,
					text_size = "$font.size.xs",
					line_height = "$font.line.xs",
					color = "$text.secondary",
					truncate = true,
				}
			end),
		},
	}
end)

local function stat_line(): string
	local stats = swarm.stats:get()
	if stats == nil then
		return ui.t("settings.swarm.stats.loading"):get()
	end
	return `{stats.tasks} · {stats.agents} · {stats.sandbox}`
end

function M.view(): Node
	return ds.Settings.Page {
		title = ui.t("settings.swarm.title"),
		description = ui.t("settings.swarm.description"),
		ds.Settings.Section {
			ds.Settings.Group {
				row("stats", {
					label = ui.t("settings.swarm.stats.label"),
					description = ui.t("settings.swarm.stats.description"),
					control = fact(stat_line),
				}),
			},
		},
		ds.Settings.Section {
			title = ui.t("settings.swarm.create.label"),
			description = ui.t("settings.swarm.create.description"),
			ui.column {
				gap = "$space.2",
				w_full = true,
				ds.TextField {
					value = prompt_draft,
					label = ui.t("settings.swarm.create.prompt"),
					placeholder = ui.t("settings.swarm.create.placeholder"),
					on_commit = function(_text: string)
						submit()
					end,
					w_full = true,
				},
				ui.row {
					gap = "$space.2",
					align = "center",
					ds.Button {
						function(): string
							return ui.t("settings.swarm.create.mode", { mode = mode_choice:get() }):get()
						end,
						tone = "secondary",
						size = "sm",
						on_click = cycle_mode,
					},
					ds.Button {
						function(): string
							return ui.t("settings.swarm.create.policy", { policy = policy_choice:get() }):get()
						end,
						tone = "secondary",
						size = "sm",
						on_click = cycle_policy,
					},
					ds.Button {
						ui.t("settings.swarm.create.action"),
						size = "sm",
						on_click = submit,
					},
					ui.show(function(): boolean
						return creating:get()
					end, label(function(): string
						return ui.t("settings.swarm.create.running"):get()
					end)),
					ui.show(function(): boolean
						return create_error:get() ~= nil
					end, label(function(): string
						return create_error:get() or ""
					end)),
				},
			},
		},
		ds.Settings.Section {
			title = ui.t("settings.swarm.tasks.title"),
			description = ui.t("settings.swarm.tasks.description"),
			ui.show(
				function(): boolean
					return #tasks_list:get() == 0
				end,
				label(function(): string
					return ui.t("settings.swarm.tasks.empty"):get()
				end)
			),
			ui.column {
				gap = "$space.tight",
				w_full = true,
				ui.each(tasks_list, function(_task: swarm.Task, _i: number, task: State<swarm.Task>): Node
					return TaskRow { task = task }
				end, {
					key = function(task: swarm.Task): string
						return task.id
					end,
				}),
			},
		},
		ui.show(
			function(): boolean
				return #open_boards:get() > 0
			end,
			ds.Settings.Section {
				title = ui.t("settings.swarm.board.title"),
				description = ui.t("settings.swarm.board.description"),
				ui.each(open_boards, function(_board: swarm.Detail, _i: number, board: State<swarm.Detail>): Node
					return Board { board = board }
				end, {
					key = function(board: swarm.Detail): string
						return board.task.id
					end,
				}),
			}
		),
	}
end

return M
