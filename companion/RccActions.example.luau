-- Optional: experience-specific commands for RCC. Rename to "RccActions", place it
-- next to RccCompanion as a ModuleScript, and call them with /do <name> [arguments].
-- Raise an error to report failure. The returned text is shown in RCC.

return {
	["set-time"] = function(args: { string }, _avatar: Model?): string?
		local hour = tonumber(args[1])
		assert(hour and hour >= 0 and hour <= 24, "usage: /do set-time <0-24>")
		game:GetService("Lighting").ClockTime = hour
		return "clock set to " .. hour
	end,
}
