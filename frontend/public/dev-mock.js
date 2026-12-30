// FireSend Desktop Mock IPC for automated UI capture and validation

(function () {
  if (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke) {
    // Real Tauri environment detected, don't mock.
    return;
  }

  var initialLayout = {
    sidebarWidth: 260,
    workbenchSplitRatio: 0.5,
    bottomDockHeight: 220,
    localTreeRatio: 0.5,
    remoteTreeRatio: 0.5,
    localTreeCollapsed: false,
    remoteTreeCollapsed: false,
    utilityDrawerWidth: 340,
    utilityDrawerCollapsed: true,
  };
  window.initialLayout = initialLayout;

  let callbackId = 1;
  const eventCallbacks = new Map();

  window.__TAURI_INTERNALS__ = {
    metadata: {
      currentWindow: {
        label: 'main',
      },
    },
    transformCallback: (fn, once = false) => {
      const id = callbackId++;
      eventCallbacks.set(id, { fn, once });
      return id;
    },
    convertFileSrc: (p) => p,
    invoke: async (cmd, args = {}) => {
      return handleTauriInvoke(cmd, args);
    },
  };

  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
    unregisterListener: (event, id) => {
      eventCallbacks.delete(id);
    },
  };

  window.__TAURI__ = {
    core: {
      invoke: window.__TAURI_INTERNALS__.invoke,
    },
  };

  // Fixture Profiles
  const MOCK_PROFILES = [
    {
      id: 'prof-prod-us',
      name: 'Production Web Cluster',
      host: 'app1.us-east.company.internal',
      port: 22,
      username: 'admin',
      authKind: 'key',
      defaultRemotePath: '/var/www/production',
      allowRemoteExec: true,
      protocol: 'sftp',
      compression: null,
      transferSettings: { maxConcurrent: 4, chunkSizeBytes: 65536, autoResume: true },
      createdAt: 1728000000,
      updatedAt: 1728000000,
      proxyJump: null,
      identityFile: null,
    },
    {
      id: 'prof-stage-eu',
      name: 'Staging Gateway EU',
      host: 'eu-staging.corp.internal',
      port: 2222,
      username: 'deployer',
      authKind: 'password',
      defaultRemotePath: '/opt/staging',
      allowRemoteExec: false,
      protocol: 'sftp',
      compression: null,
      transferSettings: { maxConcurrent: 2, chunkSizeBytes: 32768, autoResume: true },
      createdAt: 1728100000,
      updatedAt: 1728100000,
      proxyJump: null,
      identityFile: null,
    },
  ];

  const MOCK_SETTINGS = {
    themeMode: 'dark',
    closeToTrayWhenIdle: false,
    suppressDeleteConfirm: false,
  };

  // SSH Candidates Generator
  function getMockCandidates(scenario = 'twelve-hosts') {
    if (scenario === 'empty') {
      return [];
    }

    const hosts = [
      {
        alias: 'prod-api-1',
        hostName: '10.0.1.10',
        user: 'ubuntu',
        port: 22,
        identityFile: '~/.ssh/id_rsa_prod',
        proxyJump: null,
        alreadyExists: scenario === 'duplicates',
        existsReason: scenario === 'duplicates' ? 'Profile with this name already exists' : null,
        hasProxyJump: false,
        warnings: [],
      },
      {
        alias: 'prod-api-2',
        hostName: '10.0.1.11',
        user: 'ubuntu',
        port: 22,
        identityFile: '~/.ssh/id_rsa_prod',
        proxyJump: null,
        alreadyExists: false,
        existsReason: null,
        hasProxyJump: false,
        warnings: [],
      },
      {
        alias: 'bastion-eu',
        hostName: 'bastion.eu-west.infra.net',
        user: 'gatekeeper',
        port: 2202,
        identityFile: '~/.ssh/id_ed25519',
        proxyJump: null,
        alreadyExists: false,
        existsReason: null,
        hasProxyJump: false,
        warnings: [],
      },
      {
        alias: 'secure-db-internal',
        hostName: 'db-master.corp.internal',
        user: 'postgres',
        port: 5432,
        identityFile: '~/.ssh/id_db_key',
        proxyJump: 'bastion-eu:2202',
        alreadyExists: false,
        existsReason: null,
        hasProxyJump: true,
        warnings: ['Unsupported directive GSSAPIAuthentication in ~/.ssh/config'],
      },
      {
        alias: 'k8s-control-plane',
        hostName: 'k8s-ctrl.cloud.io',
        user: 'root',
        port: 22,
        identityFile: null,
        proxyJump: null,
        alreadyExists: scenario === 'duplicates',
        existsReason: scenario === 'duplicates' ? 'Both alias and endpoint already exist' : null,
        hasProxyJump: false,
        warnings: [],
      },
      {
        alias: 'analytics-worker-01',
        hostName: 'spark01.data.internal',
        user: 'hdfs',
        port: 22,
        identityFile: '~/.ssh/id_data',
        proxyJump: null,
        alreadyExists: false,
        existsReason: null,
        hasProxyJump: false,
        warnings: [],
      },
      {
        alias: 'analytics-worker-02',
        hostName: 'spark02.data.internal',
        user: 'hdfs',
        port: 22,
        identityFile: '~/.ssh/id_data',
        proxyJump: null,
        alreadyExists: false,
        existsReason: null,
        hasProxyJump: false,
        warnings: [],
      },
      {
        alias: 'staging-cache',
        hostName: 'redis.stage.internal',
        user: 'redis',
        port: 6379,
        identityFile: null,
        proxyJump: 'staging-proxy.corp:22',
        alreadyExists: false,
        existsReason: null,
        hasProxyJump: true,
        warnings: [],
      },
      {
        alias: 'ci-runner-win',
        hostName: 'windows-ci.corp.internal',
        user: 'runner',
        port: 22,
        identityFile: '~/.ssh/id_ci',
        proxyJump: null,
        alreadyExists: false,
        existsReason: null,
        hasProxyJump: false,
        warnings: ['Skipped unsupported Match block for host windows-ci'],
      },
      {
        alias: 'backup-vault',
        hostName: 'storage-archive.us-west.backup.net',
        user: 'archive',
        port: 8022,
        identityFile: '~/.ssh/id_backup',
        proxyJump: null,
        alreadyExists: false,
        existsReason: null,
        hasProxyJump: false,
        warnings: [],
      },
      {
        alias: 'gpu-training-box',
        hostName: 'dgx-cluster.ai.corp',
        user: 'researcher',
        port: 22,
        identityFile: '~/.ssh/id_dgx',
        proxyJump: null,
        alreadyExists: false,
        existsReason: null,
        hasProxyJump: false,
        warnings: [],
      },
      {
        alias: 'demo-public-mirror',
        hostName: 'mirror.public.example.com',
        user: 'guest',
        port: 222,
        identityFile: null,
        proxyJump: null,
        alreadyExists: false,
        existsReason: null,
        hasProxyJump: false,
        warnings: [],
      },
    ];

    return hosts;
  }

  window.__sshImportScenario = 'twelve-hosts';

  async function handleTauriInvoke(cmd, args) {
    console.log('[MOCK IPC]', cmd, args);

    switch (cmd) {
      case 'desktop_settings_get':
        return { ok: true, data: { ...MOCK_SETTINGS } };

      case 'desktop_settings_set':
        Object.assign(MOCK_SETTINGS, args.settings || {});
        return { ok: true, data: { ...MOCK_SETTINGS } };

      case 'profiles_list':
        return { ok: true, data: [...MOCK_PROFILES] };

      case 'profiles_save':
        return { ok: true, data: { ...args.profile, id: args.profile.id || 'prof-new' } };

      case 'profiles_delete':
        return { ok: true, data: true };

      case 'connection_active':
        return { ok: true, data: null };

      case 'ssh_config_scan': {
        const scenario = window.__sshImportScenario || 'twelve-hosts';
        if (scenario === 'unreadable' || (args && args.path && args.path.includes('unreadable'))) {
          return {
            ok: false,
            error: "Cannot read SSH config at '" + (args.path || '~/.ssh/config') + "': No such file or directory (os error 2)",
          };
        }
        const entries = getMockCandidates(scenario);
        return {
          ok: true,
          data: {
            path: args.path || '~/.ssh/config',
            entries,
            globalWarnings: [
              'Skipped 1 Match block with unsupported criteria',
              'Included file ~/.ssh/conf.d/extra.conf (8 directives parsed)',
            ],
            totalFound: entries.length,
          },
        };
      }

      case 'ssh_config_import': {
        const selected = (args && args.input && args.input.selected) || [];
        return {
          ok: true,
          data: {
            importedCount: selected.length,
            skippedCount: 0,
            overwrittenCount: 0,
            importedProfileIds: selected.map((s, i) => 'prof-imp-' + i),
            errors: [],
          },
        };
      }

      case 'local_list':
        return { ok: true, data: { entries: [], path: '/' } };

      case 'remote_list':
        return { ok: true, data: { entries: [], path: '/' } };

      case 'profile_tree_get': {
        if (window.__customMockTree) {
          return { ok: true, data: window.__customMockTree };
        }
        const k8sNode = {
          folder: { id: 'f-k8s', name: 'Kubernetes Cluster', parent_id: 'f-useast', sort_order: 0, created_at: 102 },
          children: [],
          profiles: [
            { id: 'prof-k8s-master', name: 'K8s Primary Controller', host: 'k8s-ctrl.us-east.internal', username: 'kubeadmin', protocol: 'sftp', tags: ['production', 'k8s', 'us-east'], folderId: 'f-k8s' },
            { id: 'prof-k8s-worker', name: 'K8s Worker Node 01', host: 'k8s-node1.us-east.internal', username: 'kubeadmin', protocol: 'sftp', tags: ['production', 'k8s'], folderId: 'f-k8s' },
          ],
        };
        const dbNode = {
          folder: { id: 'f-db', name: 'Database Cluster', parent_id: 'f-euwest', sort_order: 0, created_at: 104 },
          children: [],
          profiles: [
            { id: 'prof-pg-master', name: 'PostgreSQL Primary DB', host: 'pg-master.eu-west.internal', username: 'postgres', protocol: 'sftp', tags: ['production', 'database', 'eu-west'], folderId: 'f-db' },
            { id: 'prof-redis', name: 'Redis Cache Node', host: 'redis01.eu-west.internal', username: 'redis', protocol: 'sftp', tags: ['cache', 'eu-west'], folderId: 'f-db' },
          ],
        };
        const usEastNode = {
          folder: { id: 'f-useast', name: 'US-East Region', parent_id: 'f-infra', sort_order: 0, created_at: 101 },
          children: [k8sNode],
          profiles: [
            { id: 'prof-bastion', name: 'US-East Bastion Host', host: 'bastion.us-east.internal', username: 'jump', protocol: 'sftp', tags: ['bastion', 'us-east', 'security'], folderId: 'f-useast' },
          ],
        };
        const euWestNode = {
          folder: { id: 'f-euwest', name: 'EU-West Region', parent_id: 'f-infra', sort_order: 1, created_at: 103 },
          children: [dbNode],
          profiles: [],
        };
        const infraNode = {
          folder: { id: 'f-infra', name: 'Infrastructure', parent_id: null, sort_order: 0, created_at: 100 },
          children: [usEastNode, euWestNode],
          profiles: [],
        };
        const devNode = {
          folder: { id: 'f-dev', name: 'Development & QA', parent_id: null, sort_order: 1, created_at: 105 },
          children: [],
          profiles: [
            { id: 'prof-qa-web', name: 'QA Frontend Staging', host: 'staging.dev.internal', username: 'tester', protocol: 'sftp', tags: ['staging', 'web', 'frontend'], folderId: 'f-dev' },
          ],
        };
        const emptyNode = {
          folder: { id: 'f-archive', name: 'Archived Projects', parent_id: null, sort_order: 2, created_at: 106 },
          children: [],
          profiles: [],
        };

        return {
          ok: true,
          data: {
            rootFolders: [infraNode, devNode, emptyNode],
            rootProfiles: [
              { id: 'prof-lab', name: 'Personal Sandbox', host: 'lab.homelab.local', username: 'alex', protocol: 'sftp', tags: ['lab', 'personal'], folderId: null },
            ],
            totalProfiles: 7,
            allTags: ['bastion', 'cache', 'database', 'eu-west', 'frontend', 'k8s', 'lab', 'personal', 'production', 'security', 'staging', 'us-east', 'web'],
          },
        };
      }

      case 'folder_create':
        return {
          ok: true,
          data: {
            id: 'f-new-' + Date.now(),
            name: (args && args.name) || 'New Folder',
            parent_id: (args && (args.parentId || args.parent_id)) || null,
            sort_order: 0,
            created_at: Date.now(),
          },
        };

      case 'folder_rename':
        return { ok: true, data: { id: args.id, name: args.name } };

      case 'folder_move':
        return { ok: true, data: { id: args.id, newParentId: args.newParentId || args.new_parent_id } };

      case 'folder_delete':
        return { ok: true, data: { id: args.id, deleted: true } };

      case 'profile_set_tags':
        return { ok: true, data: { profileId: args.profileId || args.profile_id, tags: args.tags || [] } };

      case 'tags_list':
        return {
          ok: true,
          data: ['bastion', 'cache', 'database', 'eu-west', 'frontend', 'k8s', 'lab', 'personal', 'production', 'security', 'staging', 'us-east', 'web'],
        };

      case 'transfer_list':
        return { ok: true, data: [] };

      case 'transfer_list_completed':
        return { ok: true, data: [] };

      default:
        return { ok: true, data: null };
    }
  }
})();
