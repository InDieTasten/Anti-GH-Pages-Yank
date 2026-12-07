import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import './styles.css';
import { Link, useLocation } from './ui';
import { Dashboard } from './pages/Dashboard';
import { Findings } from './pages/Findings';
import { Domains } from './pages/Domains';
import { DomainView } from './pages/DomainView';
import { Jobs } from './pages/Jobs';

const NAV = [
  { to: '/', label: 'Dashboard' },
  { to: '/findings', label: 'Findings' },
  { to: '/domains', label: 'Domains' },
  { to: '/jobs', label: 'Jobs' },
];

function App() {
  const { pathname } = useLocation();
  let page;
  if (pathname === '/') page = <Dashboard />;
  else if (pathname === '/findings') page = <Findings />;
  else if (pathname === '/domains') page = <Domains />;
  else if (pathname.startsWith('/domains/')) page = <DomainView name={decodeURIComponent(pathname.slice(9))} />;
  else if (pathname === '/jobs') page = <Jobs />;
  else page = <div className="card empty">Nothing here. <Link to="/">Back to the dashboard</Link></div>;

  const active = (to: string) => (to === '/' ? pathname === '/' : pathname.startsWith(to));
  return (
    <div className="app">
      <header className="topbar">
        <Link to="/" className="brand">
          anti-yank<span>GitHub Pages takeover monitor</span>
        </Link>
        <nav className="nav">
          {NAV.map((n) => (
            <Link key={n.to} to={n.to} className={active(n.to) ? 'active' : undefined}>
              {n.label}
            </Link>
          ))}
        </nav>
      </header>
      <main className="main">{page}</main>
    </div>
  );
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
