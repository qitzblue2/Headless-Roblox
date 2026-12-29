--!strict
-- Shows /chat and /whisper messages sent from RCC in the chat window.
-- Put this LocalScript in StarterPlayer > StarterPlayerScripts.

local ReplicatedStorage = game:GetService("ReplicatedStorage")
local TextChatService = game:GetService("TextChatService")

-- System messages render rich text, so escape it.
local function escape(text: string): string
	local escaped = text:gsub("&", "&amp;"):gsub("<", "&lt;"):gsub(">", "&gt;")
	return escaped
end

local display = ReplicatedStorage:WaitForChild("RccMessage") :: RemoteEvent
display.OnClientEvent:Connect(function(text: string, private: boolean)
	local channels = TextChatService:WaitForChild("TextChannels")
	local general = channels:WaitForChild("RBXGeneral") :: TextChannel
	general:DisplaySystemMessage((if private then "[RCC, to you] " else "[RCC] ") .. escape(text))
end)
