--!strict
-- Oku thin window launcher for Tern (Pattern A: ADR 0001).
-- Opens the native Rust `oku` Surface App directly inside a Tern PTY pane.

local function shell_quote(s: string): string
	return "'" .. string.gsub(s, "'", "'\\''") .. "'"
end

local function oku_bin(): string
	local explicit = tern.getenv("OKU_BIN")
	if explicit and explicit ~= "" then
		return shell_quote(explicit)
	end
	return "oku"
end

local function focused_cwd(cx: WindowCx): string?
	local id = cx.session:focused()
	for _, pane in cx.session:panes() do
		if pane.pane == id then
			return pane.cwd
		end
	end
	return nil
end

local function launch(cx: WindowCx, subcommand: string, new_tab: boolean)
	local command = oku_bin() .. " " .. subcommand
	local cwd = focused_cwd(cx)
	local focused = cx.session:focused()
	local spec: Launch = { cwd = cwd, command = command }

	if new_tab or focused == nil then
		cx.layout:new_tab(spec)
	else
		local pane = cx.layout:split(focused, "right", spec)
		if pane ~= nil then
			cx.layout:focus(pane)
		end
	end
end

tern.command({
	id = "learn",
	title = "Oku: Learn",
	icon = "book",
	run = function(cx: WindowCx)
		launch(cx, "learn", false)
	end,
})

tern.command({
	id = "learn_tab",
	title = "Oku: Learn (New Tab)",
	icon = "book",
	run = function(cx: WindowCx)
		launch(cx, "learn", true)
	end,
})

tern.command({
	id = "practice",
	title = "Oku: Practice",
	icon = "check",
	run = function(cx: WindowCx)
		launch(cx, "practice", false)
	end,
})

tern.command({
	id = "resume",
	title = "Oku: Resume",
	icon = "history",
	run = function(cx: WindowCx)
		launch(cx, "resume", false)
	end,
})

tern.command({
	id = "graph",
	title = "Oku: Graph",
	icon = "git-branch",
	run = function(cx: WindowCx)
		launch(cx, "graph", true)
	end,
})

tern.command({
	id = "graph_split",
	title = "Oku: Graph (Split)",
	icon = "git-branch",
	run = function(cx: WindowCx)
		launch(cx, "graph", false)
	end,
})
