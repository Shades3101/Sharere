export function Section({ title, hint, action, children }: {
  title: string;
  hint?: string;
  action?: React.ReactNode;
  children: React.ReactNode;
}) {
  return (
    <section className="mt-7">
      <div className="mb-3 flex items-baseline gap-3">
        <h2 className="text-[17px] font-bold tracking-tight">{title}</h2>
        {hint && <span className="hidden truncate text-xs text-muted-foreground sm:inline">{hint}</span>}
        {action && <div className="ml-auto">{action}</div>}
      </div>
      {children}
    </section>
  );
}
