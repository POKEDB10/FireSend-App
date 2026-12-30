import { Component } from 'react';
import { Button } from './ui/Button.jsx';
import { clearStoredLayout } from '../services/layoutReset.js';

function formatError(error) {
  if (!error) return 'Unexpected startup error';
  if (typeof error === 'string') return error;
  if (error instanceof Error) return error.message || error.name || 'Unexpected startup error';
  return String(error);
}

export default class AppRecoveryBoundary extends Component {
  constructor(props) {
    super(props);
    this.state = { error: null };
  }

  static getDerivedStateFromError(error) {
    return { error };
  }

  componentDidCatch(error, info) {
    this.props.onError?.(error, info);
  }

  handleRetry = () => {
    this.setState({ error: null });
  };

  handleResetLayout = () => {
    clearStoredLayout();
    if (typeof window !== 'undefined' && window.location) {
      window.location.reload();
    }
  };

  render() {
    if (this.state.error) {
      return (
        <div
          className="fs-app-recovery"
          role="alert"
          style={{
            minHeight: '100vh',
            display: 'flex',
            flexDirection: 'column',
            alignItems: 'center',
            justifyContent: 'center',
            gap: 12,
            padding: 24,
            background: '#1a1a1a',
            color: '#f1f1f1',
            textAlign: 'center',
          }}
        >
          <h1 className="fs-app-recovery__title" style={{ margin: 0, fontSize: 20, fontWeight: 600, color: '#f1f1f1' }}>
            FireSend could not start
          </h1>
          <p className="fs-app-recovery__desc" style={{ margin: 0, maxWidth: 720, fontSize: 13, color: '#d1d1d1' }}>
            Retry starts it again. Reset layout clears the column widths, panel positions and folder states stored on this computer, then restarts. Themes, bookmarks and connections are kept.
          </p>
          <p className="fs-app-recovery__error" style={{ margin: 0, maxWidth: 880, fontSize: 12, color: '#f68989', wordBreak: 'break-word' }}>
            {formatError(this.state.error)}
          </p>
          <div className="fs-app-recovery__actions" style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <Button
              variant="recovery"
              onClick={this.handleRetry}
              style={{
                border: '1px solid #595959',
                background: '#353535',
                color: '#f1f1f1',
                borderRadius: 'var(--fs-radius-8)',
                padding: 'var(--fs-space-7) var(--fs-space-14)',
                cursor: 'pointer',
              }}
            >
              Retry
            </Button>
            <Button
              variant="recovery" tone="danger"
              onClick={this.handleResetLayout}
              style={{
                border: '1px solid rgba(255, 143, 156, 0.45)',
                background: 'rgba(255, 143, 156, 0.08)',
                color: '#f68989',
                borderRadius: 'var(--fs-radius-8)',
                padding: 'var(--fs-space-7) var(--fs-space-14)',
                cursor: 'pointer',
              }}
            >
              Reset layout
            </Button>
          </div>
        </div>
      );
    }
    return this.props.children;
  }
}
