import { Bar, BarChart, CartesianGrid, ResponsiveContainer, Tooltip, XAxis, YAxis } from 'recharts'
import type { Day } from './model'

function prefersReducedMotion() {
  return typeof window !== 'undefined' && window.matchMedia('(prefers-reduced-motion: reduce)').matches
}

export default function Trend({ days }: { days: Day[] }) {
  const animate = !prefersReducedMotion()
  return (
    <div className="trend-plot">
      <ResponsiveContainer width="100%" height="100%">
        <BarChart data={days} margin={{ left: -22, right: 5, top: 6, bottom: 0 }} barCategoryGap="32%">
          <CartesianGrid vertical={false} stroke="var(--stroke)" strokeDasharray="3 3" />
          <XAxis dataKey="date" tickFormatter={(value: string) => value.slice(5).replace('-', '/')} tickLine={false} axisLine={false} tick={{ fill: 'var(--muted)', fontSize: 11 }} />
          <YAxis allowDecimals={false} tickLine={false} axisLine={false} tick={{ fill: 'var(--muted)', fontSize: 11 }} />
          <Tooltip
            cursor={{ fill: 'var(--tint)', radius: 6 }}
            contentStyle={{
              background: 'var(--panel)',
              border: '1px solid var(--stroke)',
              borderRadius: 12,
              boxShadow: '0 8px 24px rgb(24 16 38 / 0.14)',
              fontSize: 12,
            }}
          />
          <Bar dataKey="interruptions" name="观察到起点的中断" fill="var(--chart-muted)" radius={[5, 5, 0, 0]} maxBarSize={26} isAnimationActive={animate} animationBegin={0} animationDuration={220} animationEasing="ease-out" />
          <Bar dataKey="confirmed_recoveries" name="已确认恢复" fill="var(--accent)" radius={[5, 5, 0, 0]} maxBarSize={26} isAnimationActive={animate} animationBegin={0} animationDuration={220} animationEasing="ease-out" />
        </BarChart>
      </ResponsiveContainer>
    </div>
  )
}
