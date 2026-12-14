local rules = {}

if facts.flags.no_submit then
    table.insert(rules, { priority = 5, submit = false })
end

if facts.flags.restricted then
    table.insert(rules, { priority = 10, weight = 0.03, pending = 1, daily_jobs = 1 })
    table.insert(rules, { priority = 20, review = true, hide_percent = 30 })
end

if facts.verified_contributions >= 10 then
    table.insert(rules, { priority = 50, weight = 1.5, daily_jobs = 12 })
end

table.insert(rules, {
    priority = 1000, parallel = 2, pending = 2, daily_jobs = 8,
    weight = 1, review = false, hide_percent = 0
})

return rules
