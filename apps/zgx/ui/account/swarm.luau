-- Swarm data layer: the task list, engine stats, and the open task's live
-- board, mirrored from the engine's swarm subsystem (src/swarm.rs).
-- Every call rides the engine's Swarm* RPC methods.

local M = {}

export type Task = {
	id: string,
	prompt: string,
	mode: string,
	policy: string,
	status: string,
	summary: string,
	error: string,
	createdAt: string,
	updatedAt: string,
	stepCount: number,
	stepsDone: number,
	progress: number,
}

export type Step = {
	id: string,
	taskId: string,
	idx: number,
	title: string,
	kind: string,
	status: string,
	detail: string,
	agentId: string?,
	createdAt: string,
	updatedAt: string,
}

export type Agent = {
	id: string,
	taskId: string,
	parentId: string?,
	name: string,
	role: string,
	layer: number,
	status: string,
	cursor: number,
	actionCount: number,
	createdAt: string,
	updatedAt: string,
}

export type Artifact = {
	id: string,
	taskId: string,
	agentId: string,
	path: string,
	language: string,
	content: string,
	verified: string,
	note: string,
	createdAt: string,
	updatedAt: string,
}

export type SwarmEvent = {
	seq: number,
	taskId: string,
	agentId: string?,
	kind: string,
	payload: { [string]: any },
	ts: string,
}

export type Detail = {
	task: Task,
	steps: { Step },
	agents: { Agent },
	artifacts: { Artifact },
	events: { SwarmEvent },
}

export type Stats = {
	tasks: number,
	runningTasks: number,
	agents: number,
	sandbox: string,
	rivetMirror: boolean,
	omniroute: boolean,
}

M.tasks = ui.shared("swarm.tasks", {} :: { Task })
M.stats = ui.shared("swarm.stats", nil :: Stats?)
M.board = ui.shared("swarm.task", nil :: Detail?)

function M.create(prompt: string, mode: string, policy: string): any
	return ui.call("swarm.create", { prompt = prompt, mode = mode, policy = policy })
end

function M.open(id: string)
	return ui.invoke("swarm.open", { taskId = id })
end

function M.close()
	return ui.invoke("swarm.close", nil)
end

function M.cancel(id: string): any
	return ui.call("swarm.cancel", { taskId = id })
end

function M.pause(id: string)
	return ui.invoke("swarm.pause", { taskId = id })
end

function M.resume(id: string)
	return ui.invoke("swarm.resume", { taskId = id })
end

function M.refresh_stats()
	return ui.invoke("swarm.stats", nil)
end

return M
