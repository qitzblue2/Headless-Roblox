-- End-to-end test: the real RCC binary against the real companion script.
-- Only the Roblox engine and web services are faked. Run with Lune:
--   lune run tests/e2e/run.luau <path to rcc binary>

local fs = require("@lune/fs")
local luau = require("@lune/luau")
local net = require("@lune/net")
local process = require("@lune/process")
local roblox = require("@lune/roblox")
local serde = require("@lune/serde")
local task = require("@lune/task")

local BINARY = process.args[1] or "target/debug/rcc"
local PORT = 18643
local PLACE, UNIVERSE, KEY = 2000, 1000, "E2E-SECRET-KEY"
local JOB = "11111111-2222-3333-4444-555555555555"
local OPERATOR = 156

-- ------------------------------------------------------------ Fake engine

local subscribers, items, shown, closers = {}, {}, {}, {}

local function fakeModel()
	local model = { Name = "", Parent = nil :: any, destroyed = false }
	local root = { Position = roblox.Vector3.new(0, 0, 0) }
	local humanoid = { Health = 100, MaxHealth = 100, Jump = false }
	function humanoid:GetState()
		return { Name = if self.Jump then "Jumping" else "Running" }
	end
	function humanoid:MoveTo(target)
		root.Position = target
	end
	function model:FindFirstChild(name)
		return if name == "HumanoidRootPart" then root else nil
	end
	function model:FindFirstChildOfClass(class)
		return if class == "Humanoid" then humanoid else nil
	end
	function model:PivotTo(cframe)
		root.Position = cframe.Position
	end
	function model:Destroy()
		self.destroyed = true
		self.Parent = nil
	end
	return model
end

local players = {
	{ UserId = OPERATOR, Name = "builderman", Character = fakeModel() },
	-- Escape sequences in names must not reach the terminal.
	{ UserId = 7, Name = "Evil\27[31mName", Character = nil },
}
local avatars = {}

local function filtered(text)
	local clean = text:gsub("badword", "#######")
	return clean
end

local services
services = {
	MemoryStoreService = {
		GetSortedMap = function(_, name)
			assert(name == "rcc-state")
			return {
				SetAsync = function(_, key, value, ttl)
					assert(ttl > 0)
					local text = serde.encode("json", value)
					assert(#text < 32 * 1024)
					items[key] = text
				end,
				RemoveAsync = function(_, key)
					items[key] = nil
				end,
			}
		end,
	},
	MessagingService = {
		SubscribeAsync = function(_, topic, callback)
			assert(topic == "rcc-command")
			table.insert(subscribers, callback)
		end,
	},
	HttpService = {
		JSONDecode = function(_, text)
			return serde.decode("json", text)
		end,
	},
	ReplicatedStorage = {},
	Lighting = { ClockTime = 0 },
	Players = {
		MaxPlayers = 20,
		GetPlayers = function()
			return table.clone(players)
		end,
		GetPlayerByUserId = function(_, id)
			for _, player in players do
				if player.UserId == id then
					return player
				end
			end
			return nil
		end,
		CreateHumanoidModelFromDescriptionAsync = function()
			task.wait(0.05)
			local model = fakeModel()
			table.insert(avatars, model)
			return model
		end,
	},
	TextService = {
		FilterStringAsync = function(_, text, author)
			assert(author == OPERATOR)
			return {
				GetNonChatStringForBroadcastAsync = function()
					return filtered(text)
				end,
				GetNonChatStringForUserAsync = function()
					return filtered(text)
				end,
			}
		end,
	},
}

local function startCompanion()
	local source = fs.readFile("companion/RccCompanion.server.luau")
	local count
	source, count = source:gsub("OperatorUserIds = {}", "OperatorUserIds = { " .. OPERATOR .. " }")
	assert(count == 1)
	local environment
	local game = {
		JobId = JOB,
		PlaceId = PLACE,
		GetService = function(_, name)
			return assert(services[name], "service not faked: " .. name)
		end,
		BindToClose = function(_, callback)
			table.insert(closers, callback)
		end,
	}
	local module = {
		IsA = function()
			return true
		end,
	}
	environment = {
		game = game,
		workspace = {
			FindFirstChildWhichIsA = function()
				return nil
			end,
		},
		script = {
			Parent = {
				FindFirstChild = function()
					return module
				end,
			},
		},
		require = function()
			local example = fs.readFile("companion/RccActions.example.luau")
			return luau.load(example, { environment = { game = game } })()
		end,
		Instance = {
			new = function(class)
				return {
					ClassName = class,
					FireAllClients = function(_, text, private)
						table.insert(shown, { to = "*", text = text, private = private })
					end,
					FireClient = function(_, player, text, private)
						table.insert(shown, { to = player.Name, text = text, private = private })
					end,
				}
			end,
		},
		Vector3 = roblox.Vector3,
		CFrame = roblox.CFrame,
		Enum = { HumanoidRigType = { R15 = 1 } },
		task = task,
		warn = function(text)
			error("companion warned: " .. text)
		end,
	}
	task.spawn(luau.load(source, { debugName = "RccCompanion", environment = environment }))
end

-- ------------------------------------------------------------ Fake services

local function reply(status, value)
	return {
		status = status,
		headers = { ["content-type"] = "application/json" },
		body = serde.encode("json", value),
	}
end

local server = net.serve(PORT, function(request)
	local path = request.path
	if path == `/universes/v1/places/{PLACE}/universe` then
		return reply(200, { universeId = UNIVERSE })
	elseif path == "/v1/games" then
		return reply(200, { data = { { id = UNIVERSE, rootPlaceId = PLACE, name = "E2E Test", playing = 2, maxPlayers = 20 } } })
	end
	if request.headers["x-api-key"] ~= KEY then
		return reply(401, { errors = { { message = "Invalid API Key" } } })
	end
	if path == `/cloud/v2/universes/{UNIVERSE}:publishMessage` then
		local body = serde.decode("json", request.body)
		assert(body.topic == "rcc-command" and #body.message <= 1024)
		-- Deliver twice: MessagingService does not promise exactly once.
		for _ = 1, 2 do
			for _, callback in subscribers do
				task.spawn(callback, { Data = body.message, Sent = 0 })
			end
		end
		return reply(200, {})
	end
	local base = `/cloud/v2/universes/{UNIVERSE}/memory-store/sorted-maps/rcc-state/items`
	if path == base then
		local list = {}
		for id, text in items do
			table.insert(list, { id = id, value = serde.decode("json", text) })
		end
		return reply(200, { items = list })
	end
	local job = path:sub(#base + 2)
	if path:sub(1, #base) == base and items[job] then
		return reply(200, { id = job, value = serde.decode("json", items[job]) })
	end
	return reply(404, { message = "not found" })
end)

-- ------------------------------------------------------------ Scenario

local dir = process.env.TMPDIR or "/tmp"
dir = `{dir}/rcc-e2e-{math.random(1, 1e9)}`
fs.writeDir(dir)
fs.writeFile(`{dir}/pass`, "correct horse battery\n")
fs.writeFile(
	`{dir}/config.yaml`,
	`network: \{ endpoints: \{ apis: "http://127.0.0.1:{PORT}", games: "http://127.0.0.1:{PORT}" } }\n`
		.. `performance: \{ poll_interval: 1 }\naccounts: [\{ name: Main }]\ngeneral: \{ log_level: debug, log_file: "{dir}/log" }\n`
)

startCompanion()
local rcc = process.create(BINARY, { "--config", `{dir}/config.yaml`, "--data-dir", dir }, {
	env = { RCC_PASSPHRASE_FILE = `{dir}/pass`, NO_PROXY = "127.0.0.1", HOME = dir },
})
local output = ""
task.spawn(function()
	while true do
		local chunk = rcc.stdout:read()
		if not chunk then
			break
		end
		output ..= chunk
	end
end)

local seen = 1
-- Sends a line and waits for new output containing `expected`.
local function step(line, expected)
	seen = #output + 1
	rcc.stdin:write(line .. "\n")
	local deadline = os.clock() + 12
	while not output:find(expected, seen, true) do
		if os.clock() > deadline then
			print(output)
			error(`after "{line}": never saw "{expected}"`)
		end
		task.wait(0.05)
	end
	print(`ok  {line:match("^[^\n]*")}  ->  {expected}`)
end

local ok, problem = pcall(function()
	step(`/connect {PLACE}`, "account Main has no API key")
	step(`/apikey\n{KEY}`, "API key stored")
	step(`/connect {PLACE}`, "Session established with server " .. JOB)
	step("/status", "Status: CONNECTED")
	step("/position", "you have no avatar")
	step("/jump", "jump refused by the server: no living avatar")
	step("/spawn", "Avatar spawned.")
	step("/position", "Position: (0.0, 5.0, 0.0)")
	step("/move 10 5 -20.5", "move done")
	step("/position", "(10.0, 5.0, -20.5)")
	step("/jump", "jump done")
	step("/position", "State:    Jumping")
	step("/players", "Evil [31mName")
	step("/chat hello badword", "chat done")
	step("/whisper BUILDERMAN psst", "whisper done")
	step("/whisper nobody psst", "that player is not in this server")
	step("/actions", "/do set-time")
	step("/do set-time 14", "action done: clock set to 14")
	step("/do set-time 99", "action refused by the server")
	step("/do nothing", "unknown action")
	table.remove(players, 1)
	step("/chat unfiltered", "text cannot be filtered")
	assert(output:find("builderman left the server", 1, true), "leaving must be reported")
	step("/leave", "Disconnected.")
	task.wait(1.5)
	assert(#serde.decode("json", items[JOB]).sessions == 0, "the server must drop the session")
	for _, avatar in avatars do
		assert(avatar.destroyed, "an avatar was left behind")
	end
	step("/reconnect", "Session established")
	for _, close in closers do
		close()
	end
	step("/status", "the server has shut down")
	step("/leave", "Reconnection cancelled")
	step("/quit", "Goodbye.")

	assert(#avatars == 1, "duplicate deliveries must not run a command twice")
	assert(#shown == 2, "refused text must not be shown")
	assert(shown[1].text == "hello #######" and shown[1].to == "*")
	assert(shown[2].to == "builderman" and shown[2].private)
	assert(services.Lighting.ClockTime == 14)
	for name, text in { output = output, log = fs.readFile(`{dir}/log`), vault = fs.readFile(`{dir}/vault.json`) } do
		assert(not text:find(KEY, 1, true), "API key leaked into " .. name)
		assert(not text:find("battery", 1, true), "passphrase leaked into " .. name)
	end
	assert(not output:find("\27[31m", 1, true), "escape sequence reached the terminal")
end)

rcc:kill()
server:stop()
fs.removeDir(dir)
print(if ok then "\nEND-TO-END PASSED" else `\nFAILED: {problem}`)
process.exit(if ok then 0 else 1)
