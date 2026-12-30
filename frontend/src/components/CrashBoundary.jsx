import { Component, Fragment } from 'react';
import { Button } from './ui/Button.jsx';

function formatError(error) {
  if (!error) return 'Unexpected render error';
  if (typeof error === 'string') return error;
  if (error instanceof Error) return error.message || error.name || 'Unexpected render error';
  return String(error);
}

export default class CrashBoundary extends Component {
  constructor(props) {
    super(props);
    this.state = { error: null, version: 0 };
  }

  static getDerivedStateFromError(error) {
    return { error };
  }

  componentDidCatch(error, info) {
    this.props.onError?.(error, info);
  }

  handleRetry = () => {
    this.setState((previous) => ({
      error: null,
      version: previous.version + 1,
    }));
  };

  render() {
    const { children, regionLabel = 'This section' } = this.props;
    const { error, version } = this.state;
    if (error) {
      return (
        <div className="fs-crash-boundary" role="alert">
          <div className="fs-crash-boundary__title">{regionLabel} could not be shown</div>
          <div className="fs-crash-boundary__meta">Retry draws it again. Transfers keep running.</div>
          <div className="fs-crash-boundary__error">{formatError(error)}</div>
          <Button variant="crash-retry" onClick={this.handleRetry}>
            Retry
          </Button>
        </div>
      );
    }
    return <Fragment key={version}>{children}</Fragment>;
  }
}
