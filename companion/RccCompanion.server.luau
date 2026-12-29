--!strict
-- RCC companion: lets the RCC console client hold a session with this server.
-- Put this Script in ServerScriptService. See README.md for setup.
--
-- RCC -> server: MessagingService topic "rcc-command", published with your API key.
-- server -> RCC: MemoryStore sorted map "rcc-state", one item per server.
--
-- An RCC session is NOT a player. Its avatar is an NPC owned by this script.

local CONFIG = {
	-- Text typed in RCC reaches players, so Roblox's rules require it to be filtered,
	-- and the filter needs the author to be online in this server. List the user IDs of
	-- the people who operate RCC. If none of them is here, text is refused.
	OperatorUserIds = {} :: { number },
	-- Named operations for RCC's /do command: a ModuleScript next to this Script,
	-- returning { [name] = function(args: {string}, avatar: Model?): string? }.
	ActionsModule = "RccActions",
	MaxSessions = 10,
	-- Position of a new avatar if the place has no SpawnLocation.
	DefaultSpawn = Vector3.new(0, 5, 0),

	ActiveInterval = 2, -- seconds between state writes with a session attached
	IdleInterval = 15, -- and without one
	SessionTimeout = 90, -- drop a session that has not renewed for this long
}

local VERSION = 1
local TOPIC = "rcc-command"
local STATE_MAP = "rcc-state"
local MAX_PLAYERS_LISTED = 150 -- keeps an item below MemoryStore's 32 KB limit
local MAX_ACKS = 20
local STATE_TTL = 45

local MemoryStoreService = game:GetService("MemoryStoreService")
local MessagingService = game:GetService("MessagingService")
local HttpService = game:GetService("HttpService")
local ReplicatedStorage = game:GetService("ReplicatedStorage")
local Players = game:GetService("Players")
local TextService = game:GetService("TextService")

type Session = {
	sid: string,
	name: string,
	lastSeen: number,
	lastId: number,
	acks: { { id: number, ok: boolean, msg: string } },
	avatar: Model?,
}

local sessions: { [string]: Session } = {}
local rejected: { { sid: string, msg: string } } = {}
local stateMap = MemoryStoreService:GetSortedMap(STATE_MAP)
local sequence = 0
local dirty = false
local closing = false

local display = Instance.new("RemoteEvent")
display.Name = "RccMessage"
display.Parent = ReplicatedStorage

local actions: { [string]: (args: { string }, avatar: Model?) -> string? } = {}
local actionsModule = script.Parent and script.Parent:FindFirstChild(CONFIG.ActionsModule)
if actionsModule and actionsModule:IsA("ModuleScript") then
	actions = (require :: any)(actionsModule)
end

-- ---------------------------------------------------------------- State

local function round(n: number): number
	-- NaN and infinity cannot be stored.
	if n ~= n or math.abs(n) == math.huge then
		return 0
	end
	return math.round(n * 10) / 10
end

local function position(model: Model?): { number }?
	local root = model and model:FindFirstChild("HumanoidRootPart") :: BasePart?
	if not root then
		return nil
	end
	local p = root.Position
	return { round(p.X), round(p.Y), round(p.Z) }
end

local function humanoid(model: Model?): Humanoid?
	return if model then model:FindFirstChildOfClass("Humanoid") else nil
end

local function snapshot()
	sequence += 1
	local attached = {}
	for _, session in sessions do
		local avatar = nil
		local body, at = humanoid(session.avatar), position(session.avatar)
		if body and at then
			avatar = {
				pos = at,
				hp = round(body.Health),
				maxhp = round(body.MaxHealth),
				state = body:GetState().Name,
			}
		end
		table.insert(attached, { sid = session.sid, acks = session.acks, avatar = avatar })
	end

	local all = Players:GetPlayers()
	local listed, names = {}, {}
	if #attached > 0 then
		for index, player in all do
			if index > MAX_PLAYERS_LISTED then
				break
			end
			local body = humanoid(player.Character)
			table.insert(listed, {
				id = player.UserId,
				name = player.Name,
				pos = position(player.Character),
				hp = if body then round(body.Health) else nil,
			})
		end
		for name in actions do
			table.insert(names, name)
		end
		table.sort(names)
	end

	return {
		v = VERSION,
		place = game.PlaceId,
		seq = sequence,
		count = #all,
		max = Players.MaxPlayers,
		players = listed,
		sessions = attached,
		rejected = rejected,
		actions = names,
	}
end

local function writeState()
	dirty = false
	local ok, problem = pcall(function()
		stateMap:SetAsync(game.JobId, snapshot(), STATE_TTL)
	end)
	if not ok then
		warn("[RCC] Could not publish state: " .. tostring(problem))
	end
end

-- ---------------------------------------------------------------- Operations

local function removeAvatar(session: Session)
	if session.avatar then
		session.avatar:Destroy()
		session.avatar = nil
	end
end

local function endSession(session: Session)
	removeAvatar(session)
	sessions[session.sid] = nil
	dirty = true
end

local function spawnPoint(): CFrame
	local pad = workspace:FindFirstChildWhichIsA("SpawnLocation", true)
	return if pad then pad.CFrame + Vector3.new(0, 5, 0) else CFrame.new(CONFIG.DefaultSpawn)
end

-- Returns text that may be shown to `player`, or to everyone if nil.
local function filter(text: string, player: Player?): string
	for _, id in CONFIG.OperatorUserIds do
		if Players:GetPlayerByUserId(id) then
			local result = TextService:FilterStringAsync(text, id)
			return if player
				then result:GetNonChatStringForUserAsync(player.UserId)
				else result:GetNonChatStringForBroadcastAsync()
		end
	end
	error("no operator listed in OperatorUserIds is in this server, so the text cannot be filtered", 0)
end

local function requireHumanoid(session: Session): Humanoid
	local body = humanoid(session.avatar)
	if not body or body.Health <= 0 then
		error("no living avatar; use /spawn", 0)
	end
	return body :: Humanoid
end

-- Each returns an optional message, or raises an error that is reported to RCC.
local operations: { [string]: (session: Session, message: any) -> string? } = {
	attach = function()
		return nil
	end,

	spawn = function(session)
		removeAvatar(session)
		local model = Players:CreateHumanoidModelFromDescriptionAsync(
			Instance.new("HumanoidDescription"),
			Enum.HumanoidRigType.R15
		)
		-- The call above yields; the session may have ended meanwhile.
		if sessions[session.sid] ~= session then
			model:Destroy()
			return nil
		end
		removeAvatar(session) -- another spawn may have finished first
		model.Name = "RCC " .. session.name
		model:PivotTo(spawnPoint())
		model.Parent = workspace
		session.avatar = model
		return nil
	end,

	despawn = function(session)
		if not session.avatar then
			error("there is no avatar", 0)
		end
		removeAvatar(session)
		return nil
	end,

	move = function(session, message)
		if type(message.x) ~= "number" or type(message.y) ~= "number" or type(message.z) ~= "number" then
			error("bad coordinates", 0)
		end
		requireHumanoid(session):MoveTo(Vector3.new(message.x, message.y, message.z))
		return "walking; Humanoid:MoveTo gives up after 8 seconds"
	end,

	jump = function(session)
		requireHumanoid(session).Jump = true
		return nil
	end,

	say = function(_, message)
		display:FireAllClients(filter(tostring(message.text), nil), false)
		return nil
	end,

	whisper = function(_, message)
		local wanted = string.lower(tostring(message.to))
		for _, player in Players:GetPlayers() do
			if string.lower(player.Name) == wanted then
				display:FireClient(player, filter(tostring(message.text), player), true)
				return nil
			end
		end
		error("that player is not in this server", 0)
	end,

	["do"] = function(session, message)
		local action = actions[tostring(message.name)]
		if not action then
			error("unknown action", 0)
		end
		local result = action(if type(message.args) == "table" then message.args else {}, session.avatar)
		return if result ~= nil then tostring(result) else nil
	end,
}

local function reject(sid: string, reason: string)
	table.insert(rejected, { sid = sid, msg = reason })
	if #rejected > 10 then
		table.remove(rejected, 1)
	end
	dirty = true
end

local function onMessage(raw: any)
	local ok, message = pcall(HttpService.JSONDecode, HttpService, raw)
	if not ok or type(message) ~= "table" or message.v ~= VERSION or message.job ~= game.JobId then
		return -- not for this server
	end
	local sid, id, op = message.sid, message.id, message.op
	if type(sid) ~= "string" or type(id) ~= "number" or type(op) ~= "string" then
		return
	end

	local session = sessions[sid]
	if not session then
		if op ~= "attach" then
			return
		end
		local count = 0
		for _ in sessions do
			count += 1
		end
		if count >= CONFIG.MaxSessions then
			reject(sid, "this server already has the maximum number of RCC sessions")
			return
		end
		session = {
			sid = sid,
			name = string.sub(tostring(message.name), 1, 32),
			lastSeen = os.clock(),
			lastId = 0,
			acks = {},
			avatar = nil,
		}
		sessions[sid] = session
	end

	session.lastSeen = os.clock()
	-- MessagingService may repeat a message; never run a command twice.
	if id <= session.lastId then
		return
	end
	session.lastId = id
	if op == "detach" then
		endSession(session)
		return
	end

	local handler = operations[op]
	local success, result = false, "unknown operation" :: any
	if handler then
		success, result = pcall(handler, session, message)
	end
	table.insert(session.acks, {
		id = id,
		ok = success,
		msg = if result ~= nil then string.sub(tostring(result), 1, 200) else "",
	})
	if #session.acks > MAX_ACKS then
		table.remove(session.acks, 1)
	end
	dirty = true
end

-- ---------------------------------------------------------------- Main

if game.JobId == "" then
	warn("[RCC] Not running on a Roblox server (Studio); the companion is inactive.")
	return
end

game:BindToClose(function()
	closing = true
	pcall(function()
		stateMap:RemoveAsync(game.JobId)
	end)
end)

-- Subscribe before publishing any state, so that a visible server can always be reached.
while true do
	local ok, problem = pcall(function()
		MessagingService:SubscribeAsync(TOPIC, function(message)
			onMessage(message.Data)
		end)
	end)
	if ok then
		break
	end
	warn("[RCC] Could not subscribe, retrying: " .. tostring(problem))
	task.wait(10)
end

local lastWrite = -math.huge
while not closing do
	local now = os.clock()
	for _, session in sessions do
		if now - session.lastSeen > CONFIG.SessionTimeout then
			endSession(session)
		end
	end
	local interval = if next(sessions) then CONFIG.ActiveInterval else CONFIG.IdleInterval
	-- An answer is waiting: write soon, but not more than once a second.
	if now - lastWrite >= (if dirty then 1 else interval) then
		lastWrite = now
		writeState()
	end
	task.wait(0.25)
end
