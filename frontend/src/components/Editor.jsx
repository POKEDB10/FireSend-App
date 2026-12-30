import React, {
  forwardRef,
  useEffect,
  useImperativeHandle,
  useRef,
  useState,
} from 'react';
import { usePrefs } from '../services/prefs.js';
import {
  Compartment,
  EditorSelection,
  EditorState,
} from '@codemirror/state';
import {
  bracketMatching,
  foldGutter,
  foldKeymap,
  indentUnit,
  indentOnInput,
  StreamLanguage,
} from '@codemirror/language';
import {
  crosshairCursor,
  EditorView,
  drawSelection,
  dropCursor,
  highlightActiveLine,
  highlightActiveLineGutter,
  highlightSpecialChars,
  keymap,
  lineNumbers,
  rectangularSelection,
} from '@codemirror/view';
import {
  closeBrackets,
  closeBracketsKeymap,
  autocompletion,
  completionKeymap,
} from '@codemirror/autocomplete';
import {
  gotoLine,
  highlightSelectionMatches,
  openSearchPanel,
  search,
  searchKeymap,
} from '@codemirror/search';
import {
  defaultKeymap,
  history,
  historyKeymap,
  indentWithTab,
  redo,
  undo,
} from '@codemirror/commands';
import { editorTheme } from '../services/editorTheme.js';

const propertiesLanguage = StreamLanguage.define({
  startState() { return { afterSeparator: false }; },
  token(stream, state) {
    if (stream.sol()) {
      state.afterSeparator = false;
      stream.eatSpace();
      const next = stream.peek();
      if (next === '#' || next === ';') {
        stream.skipToEnd();
        return 'comment';
      }
      if (next === '[') {
        stream.next();
        stream.skipTo(']');
        stream.eat(']');
        stream.skipToEnd();
        return 'meta';
      }
    }
    if (!state.afterSeparator) {
      while (!stream.eol()) {
        const next = stream.peek();
        if (next === '=' || next === ':') break;
        stream.next();
      }
      if (stream.pos > stream.start) return 'propertyName';
      if (!stream.eol()) {
        stream.next();
        state.afterSeparator = true;
        return 'operator';
      }
      stream.skipToEnd();
      return null;
    }
    stream.eatSpace();
    stream.skipToEnd();
    state.afterSeparator = false;
    return 'string';
  },
});

function createEditableExtension(readOnly) {
  return [
    EditorState.readOnly.of(readOnly),
    EditorView.editable.of(!readOnly),
  ];
}

function createTabExtension(tabSize, useTabChar) {
  return [
    EditorState.tabSize.of(tabSize),
    indentUnit.of(useTabChar ? '\t' : ' '.repeat(tabSize)),
  ];
}

function createLinesExtension(numbers, active) {
  return [numbers ? lineNumbers() : [], active ? [highlightActiveLineGutter(), highlightActiveLine()] : []];
}

function createZoomExtension(zoomPercent, size) {
  const percent = Math.max(50, Math.min(200, Number(zoomPercent) || 100));
  const fontSize = size * (percent / 100);
  const gutterFontSize = (size - 1) * (percent / 100);
  const tooltipFontSize = size * (percent / 100);
  return EditorView.theme({
    '.cm-scroller': {
      fontSize: `${fontSize}px`,
    },
    '.cm-gutters': {
      fontSize: `${gutterFontSize}px`,
    },
    '.cm-search input, .cm-search button, .cm-search label': {
      fontSize: `${Math.max(11, fontSize * 0.88)}px`,
    },
    '.cm-tooltip': {
      fontSize: `${tooltipFontSize}px`,
    },
  });
}

const languageCache = new Map();

async function loadLanguageExtension(language) {
  if (languageCache.has(language)) {
    return languageCache.get(language);
  }
  const extension = await (async () => {
    switch (language) {
      case 'javascript': {
        const { javascript } = await import('@codemirror/lang-javascript');
        return javascript({ jsx: true });
      }
      case 'typescript': {
      const { javascript } = await import('@codemirror/lang-javascript');
      return javascript({ typescript: true, jsx: true });
    }
    case 'json': {
      const { json } = await import('@codemirror/lang-json');
      return json();
    }
    case 'html': {
      const { autoCloseTags, html } = await import('@codemirror/lang-html');
      return [html(), autoCloseTags];
    }
    case 'css': {
      const { css } = await import('@codemirror/lang-css');
      return css();
    }
    case 'sass':
    case 'scss': {
      const { css } = await import('@codemirror/lang-css');
      return css();
    }
    case 'xml': {
      const { xml } = await import('@codemirror/lang-xml');
      return xml();
    }
    case 'markdown': {
      const { markdown } = await import('@codemirror/lang-markdown');
      return markdown();
    }
    case 'yaml': {
      const { yaml } = await import('@codemirror/lang-yaml');
      return yaml();
    }
    case 'toml': {
      const { toml } = await import('@codemirror/legacy-modes/mode/toml');
      return StreamLanguage.define(toml);
    }
    case 'python': {
      const { python } = await import('@codemirror/lang-python');
      return python();
    }
    case 'rust': {
      const { rust } = await import('@codemirror/lang-rust');
      return rust();
    }
    case 'cpp': {
      const { cpp } = await import('@codemirror/lang-cpp');
      return cpp();
    }
    case 'java': {
      const { java } = await import('@codemirror/lang-java');
      return java();
    }
    case 'php': {
      const { php } = await import('@codemirror/lang-php');
      return php();
    }
    case 'sql': {
      const { sql } = await import('@codemirror/lang-sql');
      return sql();
    }
    case 'shell': {
      const { shell } = await import('@codemirror/legacy-modes/mode/shell');
      return StreamLanguage.define(shell);
    }
    case 'properties':
      return propertiesLanguage;
    case 'csharp': {
      const { csharp } = await import('@codemirror/legacy-modes/mode/clike');
      return StreamLanguage.define(csharp);
    }
    case 'c': {
      const { c } = await import('@codemirror/legacy-modes/mode/clike');
      return StreamLanguage.define(c);
    }
    case 'go': {
      const { go } = await import('@codemirror/legacy-modes/mode/go');
      return StreamLanguage.define(go);
    }
    case 'ruby': {
      const { ruby } = await import('@codemirror/legacy-modes/mode/ruby');
      return StreamLanguage.define(ruby);
    }
    case 'lua': {
      const { lua } = await import('@codemirror/legacy-modes/mode/lua');
      return StreamLanguage.define(lua);
    }
    case 'diff': {
      const { diff } = await import('@codemirror/legacy-modes/mode/diff');
      return StreamLanguage.define(diff);
    }
    case 'dockerfile': {
      const { dockerfile } = await import('@codemirror/legacy-modes/mode/dockerfile');
      return StreamLanguage.define(dockerfile);
    }
    case 'nginx': {
      const { nginx } = await import('@codemirror/legacy-modes/mode/nginx');
      return StreamLanguage.define(nginx);
    }
    case 'http': {
      const { http } = await import('@codemirror/legacy-modes/mode/http');
      return StreamLanguage.define(http);
    }
    case 'vue': {
      const { autoCloseTags, html } = await import('@codemirror/lang-html');
      return [html(), autoCloseTags];
    }
    case 'pug': {
      const { pug } = await import('@codemirror/legacy-modes/mode/pug');
      return StreamLanguage.define(pug);
    }
    case 'cql':
    case 'sqlite':
    case 'mariadb':
    case 'mysql':
    case 'postgresql':
    case 'mssql': {
      const { sql } = await import('@codemirror/lang-sql');
      return sql();
    }
    case 'text':
    default:
      return [];
    }
  })();
  if (extension) {
    languageCache.set(language, extension);
  }
  return extension;
}

const Editor = forwardRef(function Editor({
  value,
  onChange,
  language = 'text',
  readOnly = false,
  lineWrapping = false,
  useTabChar = false,
  zoomPercent = 100,
  onReady,
  onUpdate,
  onCtrlWheelZoom,
  lineEnding,
  style,
}, ref) {
  const { editorFontSize, editorTabSize: tabSize, editorLineNumbers, editorActiveLine } = usePrefs();
  const [position, setPosition] = useState('Ln 1, Col 1');
  const hostRef = useRef(null);
  const viewRef = useRef(null);
  const languageCompartmentRef = useRef(new Compartment());
  const lineWrappingCompartmentRef = useRef(new Compartment());
  const readOnlyCompartmentRef = useRef(new Compartment());
  const tabCompartmentRef = useRef(new Compartment());
  const zoomCompartmentRef = useRef(new Compartment());
  const linesCompartmentRef = useRef(new Compartment());
  const onChangeRef = useRef(onChange);
  const onReadyRef = useRef(onReady);
  const onUpdateRef = useRef(onUpdate);
  const onCtrlWheelZoomRef = useRef(onCtrlWheelZoom);
  const syncingExternalValueRef = useRef(false);
  const languageLoadTokenRef = useRef(0);

  onChangeRef.current = onChange;
  onReadyRef.current = onReady;
  onUpdateRef.current = onUpdate;
  onCtrlWheelZoomRef.current = onCtrlWheelZoom;

  useImperativeHandle(ref, () => ({
    focus() {
      viewRef.current?.focus();
    },
    getView() {
      return viewRef.current;
    },
    undo() {
      const view = viewRef.current;
      if (!view) return false;
      return undo(view);
    },
    redo() {
      const view = viewRef.current;
      if (!view) return false;
      return redo(view);
    },
    openSearch() {
      if (viewRef.current) openSearchPanel(viewRef.current);
    },
    openReplace() {
      if (!viewRef.current) return;
      openSearchPanel(viewRef.current);
      viewRef.current.dom.querySelector('.cm-search [name=replace]')?.focus();
    },
    goToLine() {
      if (viewRef.current) gotoLine(viewRef.current);
    },
  }), []);

  useEffect(() => {
    if (!hostRef.current || viewRef.current) return undefined;

    const updateListener = EditorView.updateListener.of((update) => {
      if (update.docChanged) {
        const nextValue = update.state.doc.toString();
        if (syncingExternalValueRef.current) {
          syncingExternalValueRef.current = false;
        } else {
          onChangeRef.current?.(nextValue);
        }
      }
      if (update.selectionSet || update.docChanged) {
        const { head } = update.state.selection.main;
        const line = update.state.doc.lineAt(head);
        setPosition(`Ln ${line.number}, Col ${head - line.from + 1}`);
      }
      onUpdateRef.current?.(update);
    });

    const ctrlWheelHandler = EditorView.domEventHandlers({
      wheel(event) {
        if (!event.ctrlKey) return false;
        if (typeof onCtrlWheelZoomRef.current !== 'function') return false;
        const handled = onCtrlWheelZoomRef.current(event);
        return Boolean(handled);
      },
    });

    const state = EditorState.create({
      doc: value ?? '',
      extensions: [
        linesCompartmentRef.current.of(createLinesExtension(editorLineNumbers, editorActiveLine)),
        foldGutter({
          markerDOM(open) {
            const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
            svg.setAttribute('viewBox', '0 0 24 24');
            svg.setAttribute('width', '11');
            svg.setAttribute('height', '11');
            svg.setAttribute('fill', 'none');
            svg.setAttribute('stroke', 'currentColor');
            svg.setAttribute('stroke-width', '2');
            svg.setAttribute('stroke-linecap', 'round');
            svg.setAttribute('stroke-linejoin', 'round');
            const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
            path.setAttribute('d', open ? 'M6 9l6 6 6-6' : 'M9 18l6-6-6-6');
            svg.appendChild(path);
            return svg;
          },
        }),
        highlightSpecialChars(),
        drawSelection(),
        dropCursor(),
        highlightSelectionMatches({ minSelectionLength: 2 }),
        bracketMatching(),
        rectangularSelection(),
        crosshairCursor(),
        closeBrackets(),
        indentOnInput(),
        autocompletion({ defaultKeymap: true }),
        history(),
        search({ top: true }),
        EditorState.allowMultipleSelections.of(true),
        keymap.of([
          ...closeBracketsKeymap,
          ...defaultKeymap,
          ...historyKeymap,
          ...foldKeymap,
          ...searchKeymap,
          ...completionKeymap,
          indentWithTab,
        ]),
        EditorView.contentAttributes.of({
          spellcheck: 'false',
          autocorrect: 'off',
          autocapitalize: 'off',
        }),
        editorTheme,
        zoomCompartmentRef.current.of(createZoomExtension(zoomPercent, editorFontSize)),
        languageCompartmentRef.current.of([]),
        lineWrappingCompartmentRef.current.of(lineWrapping ? EditorView.lineWrapping : []),
        readOnlyCompartmentRef.current.of(createEditableExtension(readOnly)),
        tabCompartmentRef.current.of(createTabExtension(tabSize, useTabChar)),
        ctrlWheelHandler,
        updateListener,
      ],
    });

    const view = new EditorView({ state, parent: hostRef.current });
    viewRef.current = view;
    onReadyRef.current?.(view);

    return () => {
      view.destroy();
      viewRef.current = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    const view = viewRef.current;
    if (!view) return;

    const currentValue = view.state.doc.toString();
    const nextValue = value ?? '';
    if (currentValue === nextValue) return;

    const { selection } = view.state;
    const { scrollTop, scrollLeft } = view.scrollDOM;
    const nextSelection = EditorSelection.create(
      selection.ranges.map((range) => EditorSelection.range(
        Math.min(range.anchor, nextValue.length),
        Math.min(range.head, nextValue.length),
      )),
      selection.mainIndex,
    );

    syncingExternalValueRef.current = true;
    view.dispatch({
      changes: { from: 0, to: currentValue.length, insert: nextValue },
      selection: nextSelection,
    });

    requestAnimationFrame(() => {
      if (!viewRef.current) return;
      viewRef.current.scrollDOM.scrollTop = scrollTop;
      viewRef.current.scrollDOM.scrollLeft = scrollLeft;
    });
  }, [value]);

  useEffect(() => {
    viewRef.current?.dispatch({
      effects: lineWrappingCompartmentRef.current.reconfigure(
        lineWrapping ? EditorView.lineWrapping : [],
      ),
    });
  }, [lineWrapping]);

  useEffect(() => {
    viewRef.current?.dispatch({
      effects: readOnlyCompartmentRef.current.reconfigure(createEditableExtension(readOnly)),
    });
  }, [readOnly]);

  useEffect(() => {
    viewRef.current?.dispatch({
      effects: tabCompartmentRef.current.reconfigure(createTabExtension(tabSize, useTabChar)),
    });
  }, [tabSize, useTabChar]);

  useEffect(() => {
    viewRef.current?.dispatch({
      effects: zoomCompartmentRef.current.reconfigure(createZoomExtension(zoomPercent, editorFontSize)),
    });
  }, [zoomPercent, editorFontSize]);

  useEffect(() => {
    viewRef.current?.dispatch({
      effects: linesCompartmentRef.current.reconfigure(createLinesExtension(editorLineNumbers, editorActiveLine)),
    });
  }, [editorLineNumbers, editorActiveLine]);

  useEffect(() => {
    const view = viewRef.current;
    if (!view) return undefined;

    let cancelled = false;
    const token = ++languageLoadTokenRef.current;

    loadLanguageExtension(language)
      .then((extension) => {
        if (cancelled || !viewRef.current || languageLoadTokenRef.current !== token) return;
        viewRef.current.dispatch({
          effects: languageCompartmentRef.current.reconfigure(extension),
        });
      })
      .catch((error) => {
        console.warn(`[Editor] Failed to load language "${language}":`, error);
        if (cancelled || !viewRef.current || languageLoadTokenRef.current !== token) return;
        viewRef.current.dispatch({
          effects: languageCompartmentRef.current.reconfigure([]),
        });
      });

    return () => {
      cancelled = true;
    };
  }, [language]);

  return (
    <div className="fs-full-editor-root" style={style}>
      <div className="fs-full-editor-body" ref={hostRef} />
      <div className="fs-full-editor-status">
        <span>{position}</span>
        <span>{language}</span>
        {lineEnding && <><span>UTF-8</span><span>{lineEnding}</span></>}
      </div>
    </div>
  );
});

export default Editor;
