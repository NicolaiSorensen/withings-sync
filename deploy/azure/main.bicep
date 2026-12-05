// withings-sync on Azure, inside garmin-sync's resource group and on its shared resources.
//
// Shared with garmin, referenced as `existing` and never redeclared here, so a deployment of
// this template cannot change them: the Container Apps environment, the PostgreSQL server
// (a separate `withings` database with its own roles), the registry, the Key Vault and the
// Log Analytics workspace behind the environment. garmin-ingest and garmin-mcp are not
// referenced at all.
//
// setup.ps1 deploys this in two stages, the second a superset of the first:
//   data   the three withings identities, AcrPull for them, the DSN secrets, per-secret read
//          access, the provision job (then setup.ps1 runs it: database + roles)
//   apps   + withings-ingest (a scheduled job: one round every 30 minutes) and withings-mcp
//          (bearer token in front, scales to zero)
//
// Who can do what:
//   withings-id-ingest     reads withings-dsn, the client id and secret (once they exist) and
//                          withings-session-seed while seeding
//   withings-id-mcp        reads withings-mcp-dsn and withings-mcp-token
//   withings-id-provision  reads pg-admin-password (garmin's server admin) and the two
//                          withings role passwords
// All three may pull images. None can read garmin's other secretNames.

targetScope = 'resourceGroup'

@allowed([
  'data'
  'apps'
])
param stage string = 'apps'
param location string = resourceGroup().location
@minLength(3)
@maxLength(12)
param prefix string = 'withings'

@description('The existing shared resources in this resource group.')
param environmentName string = 'garmin-env'
param registryName string = 'garminacrcvd7h5ld'
param keyVaultName string = 'garmin-kv-cvd7h5ld'
param postgresName string = 'garmin-pg-morh6i34'
param postgresAdminLogin string = 'garminadmin'
@description('The Key Vault secret holding the server admin password (garmin-sync wrote it).')
param postgresAdminSecretName string = 'pg-admin-password'

@description('Tag of withings-sync (deploy/Dockerfile) in the registry.')
param imageTag string = ''
@description('Tag of withings-azure (deploy/azure/Dockerfile: the auth proxy and psql) in the registry.')
param opsImageTag string = ''

@description('The label the session and its auth errors are stored under (ingest_session.account_id). Not a credential.')
param account string = 'owner'
param timeZone string = 'UTC'
@description('How often the ingester runs (cron, UTC). Withings asks for no more than every 10 minutes.')
param ingestSchedule string = '*/30 * * * *'
@description('Mount the Key Vault secret withings-session-seed as /seed/session.json and point WITHINGS_SESSION_FROM at it. One run only: see README.md.')
param seedSession bool = false
@description('Hand withings-client-id / withings-client-secret to the ingester. setup.ps1 sets it when both secrets exist: a reference to a missing secret fails the deployment.')
param clientCredentials bool = false
@description('Comma-separated IPv4 addresses or CIDR ranges allowed to reach withings-mcp. Empty = any address (the bearer token is still required).')
param mcpAllowedIps string = ''
@description('Write the DSN secretNames. A new secret version restarts the apps, so setup.ps1 sets it only when a DSN is missing.')
param writeDsns bool = true

var tags = {
  app: 'withings'
}
var names = {
  keyVault: keyVaultName
  ingest: '${prefix}-ingest'
  mcp: '${prefix}-mcp'
  provision: '${prefix}-provision'
}
// Every name is prefixed: the vault is shared with garmin, whose own secrets are named
// mcp-token, db-ingest-password, ... and must never be reused or overwritten.
var secretNames = {
  dsn: '${prefix}-dsn'
  mcpDsn: '${prefix}-mcp-dsn'
  mcpToken: '${prefix}-mcp-token'
  ingestPassword: '${prefix}-db-ingest-password'
  mcpPassword: '${prefix}-db-mcp-password'
  clientId: '${prefix}-client-id'
  clientSecret: '${prefix}-client-secret'
  seed: '${prefix}-session-seed'
  pgAdmin: postgresAdminSecretName
}
var acrPullRoleId = '7f951dda-4ed3-4680-a7ca-43fe172d538d'

resource env 'Microsoft.App/managedEnvironments@2025-07-01' existing = {
  name: environmentName
}

resource acr 'Microsoft.ContainerRegistry/registries@2025-04-01' existing = {
  name: registryName
}

resource kv 'Microsoft.KeyVault/vaults@2024-11-01' existing = {
  name: keyVaultName
}

resource pg 'Microsoft.DBforPostgreSQL/flexibleServers@2025-08-01' existing = {
  name: postgresName
}

// ---------------------------------------------------------------------------------------- data

// Order matters below: ids[0] ingest, ids[1] mcp, ids[2] provision.
var identityNames = [
  'ingest'
  'mcp'
  'provision'
]

resource ids 'Microsoft.ManagedIdentity/userAssignedIdentities@2024-11-30' = [
  for n in identityNames: {
    name: '${prefix}-id-${n}'
    location: location
    tags: tags
  }
]

resource pull 'Microsoft.Authorization/roleAssignments@2022-04-01' = [
  for (n, i) in identityNames: {
    name: guid(acr.id, '${prefix}-${n}', acrPullRoleId)
    scope: acr
    properties: {
      principalId: ids[i].properties.principalId
      principalType: 'ServicePrincipal'
      roleDefinitionId: subscriptionResourceId('Microsoft.Authorization/roleDefinitions', acrPullRoleId)
    }
  }
]

module data 'data.bicep' = {
  name: '${prefix}-data-module'
  params: {
    location: location
    tags: tags
    names: names
    secretNames: secretNames
    identities: {
      ingest: {
        id: ids[0].id
        principalId: ids[0].properties.principalId
      }
      mcp: {
        id: ids[1].id
        principalId: ids[1].properties.principalId
      }
      provision: {
        id: ids[2].id
        principalId: ids[2].properties.principalId
      }
    }
    postgresFqdn: pg.properties.fullyQualifiedDomainName
    postgresAdminLogin: postgresAdminLogin
    ingestPassword: kv.getSecret(secretNames.ingestPassword)
    mcpPassword: kv.getSecret(secretNames.mcpPassword)
    writeDsns: writeDsns
    seedSession: seedSession
    clientCredentials: clientCredentials
    environmentId: env.id
    registryServer: acr.properties.loginServer
    opsImage: '${acr.properties.loginServer}/withings-azure:${opsImageTag}'
  }
  dependsOn: [
    pull
  ]
}

// ---------------------------------------------------------------------------------------- apps

var vaultUri = kv.properties.vaultUri
var image = '${acr.properties.loginServer}/withings-sync:${imageTag}'
var mcpHost = '${names.mcp}.${env.properties.defaultDomain}'
var allowedIps = filter(map(split(mcpAllowedIps, ','), ip => trim(ip)), ip => !empty(ip))

// A scheduled job rather than an always-on app: one round (backfill while any is left, then
// one pass) every 30 minutes, billed for the seconds it runs. The timeout is shorter than the
// interval and parallelism is 1, so two rounds never spend the same refresh token; the
// runner also locks the session row while it refreshes.
resource ingest 'Microsoft.App/jobs@2025-07-01' = if (stage == 'apps') {
  name: names.ingest
  location: location
  tags: tags
  identity: {
    type: 'UserAssigned'
    userAssignedIdentities: {
      '${ids[0].id}': {}
    }
  }
  properties: {
    environmentId: env.id
    workloadProfileName: 'Consumption'
    configuration: {
      triggerType: 'Schedule'
      replicaTimeout: 1200
      replicaRetryLimit: 0
      scheduleTriggerConfig: {
        cronExpression: ingestSchedule
        parallelism: 1
        replicaCompletionCount: 1
      }
      registries: [
        {
          server: acr.properties.loginServer
          identity: ids[0].id
        }
      ]
      secrets: concat(
        [
          {
            name: 'withings-dsn'
            keyVaultUrl: '${vaultUri}secrets/${secretNames.dsn}'
            identity: ids[0].id
          }
        ],
        clientCredentials
          ? [
              {
                name: 'client-id'
                keyVaultUrl: '${vaultUri}secrets/${secretNames.clientId}'
                identity: ids[0].id
              }
              {
                name: 'client-secret'
                keyVaultUrl: '${vaultUri}secrets/${secretNames.clientSecret}'
                identity: ids[0].id
              }
            ]
          : [],
        seedSession
          ? [
              {
                name: 'session-seed'
                keyVaultUrl: '${vaultUri}secrets/${secretNames.seed}'
                identity: ids[0].id
              }
            ]
          : []
      )
    }
    template: {
      containers: [
        {
          name: 'ingest'
          image: image
          command: [
            '/usr/local/bin/withings-ingest'
            '--once'
          ]
          env: concat(
            [
              {
                name: 'WITHINGS_DSN'
                secretRef: 'withings-dsn'
              }
              {
                name: 'WITHINGS_ACCOUNT'
                value: account
              }
              {
                name: 'TZ'
                value: timeZone
              }
            ],
            clientCredentials
              ? [
                  {
                    name: 'WITHINGS_CLIENT_ID'
                    secretRef: 'client-id'
                  }
                  {
                    name: 'WITHINGS_CLIENT_SECRET'
                    secretRef: 'client-secret'
                  }
                ]
              : [],
            seedSession
              ? [
                  {
                    name: 'WITHINGS_SESSION_FROM'
                    value: '/seed/session.json'
                  }
                ]
              : []
          )
          resources: {
            cpu: json('0.25')
            memory: '0.5Gi'
          }
          volumeMounts: seedSession
            ? [
                {
                  volumeName: 'seed'
                  mountPath: '/seed'
                }
              ]
            : []
        }
      ]
      volumes: seedSession
        ? [
            {
              name: 'seed'
              storageType: 'Secret'
              secrets: [
                {
                  secretRef: 'session-seed'
                  path: 'session.json'
                }
              ]
            }
          ]
        : []
    }
  }
  dependsOn: [
    data
  ]
}

// withings-mcp has no authentication of its own, so the ingress points at the `auth`
// container (Caddy, deploy/azure/Caddyfile), which forwards to the server on loopback only
// when the request carries `Authorization: Bearer <withings-mcp-token>`. Scales to zero.
resource mcp 'Microsoft.App/containerApps@2025-07-01' = if (stage == 'apps') {
  name: names.mcp
  location: location
  tags: tags
  identity: {
    type: 'UserAssigned'
    userAssignedIdentities: {
      '${ids[1].id}': {}
    }
  }
  properties: {
    environmentId: env.id
    workloadProfileName: 'Consumption'
    configuration: {
      activeRevisionsMode: 'Single'
      maxInactiveRevisions: 3
      ingress: {
        external: true
        targetPort: 8080
        transport: 'auto'
        allowInsecure: false
        ipSecurityRestrictions: map(allowedIps, (ip, i) => {
          name: 'allow-${i}'
          ipAddressRange: ip
          action: 'Allow'
        })
        traffic: [
          {
            latestRevision: true
            weight: 100
          }
        ]
      }
      registries: [
        {
          server: acr.properties.loginServer
          identity: ids[1].id
        }
      ]
      secrets: [
        {
          name: 'withings-mcp-dsn'
          keyVaultUrl: '${vaultUri}secrets/${secretNames.mcpDsn}'
          identity: ids[1].id
        }
        {
          name: 'mcp-token'
          keyVaultUrl: '${vaultUri}secrets/${secretNames.mcpToken}'
          identity: ids[1].id
        }
      ]
    }
    template: {
      containers: [
        {
          name: 'mcp'
          image: image
          command: [
            '/usr/local/bin/withings-mcp'
          ]
          env: [
            {
              name: 'WITHINGS_MCP_DSN'
              secretRef: 'withings-mcp-dsn'
            }
            {
              // Loopback only: the auth container is the one way in.
              name: 'WITHINGS_MCP_HOST'
              value: '127.0.0.1'
            }
            {
              name: 'WITHINGS_MCP_PORT'
              value: '8000'
            }
            {
              // The proxy passes the public Host through, so this is the one name allowed.
              name: 'WITHINGS_MCP_ALLOWED_HOSTS'
              value: mcpHost
            }
            {
              name: 'TZ'
              value: timeZone
            }
          ]
          resources: {
            cpu: json('0.25')
            memory: '0.5Gi'
          }
        }
        {
          name: 'auth'
          image: '${acr.properties.loginServer}/withings-azure:${opsImageTag}'
          command: [
            '/bin/sh'
            '-c'
            // Fail closed: with no token the matcher would be the literal "Bearer ".
            '[ "\${#WITHINGS_MCP_TOKEN}" -ge 32 ] || { echo "WITHINGS_MCP_TOKEN is missing or too short" >&2; exit 1; }; exec /usr/local/bin/caddy run --config /etc/caddy/Caddyfile --adapter caddyfile'
          ]
          env: [
            {
              name: 'WITHINGS_MCP_TOKEN'
              secretRef: 'mcp-token'
            }
          ]
          resources: {
            cpu: json('0.25')
            memory: '0.5Gi'
          }
          probes: [
            {
              // Answers only once withings-mcp behind it does: /healthz runs a query.
              type: 'Startup'
              httpGet: {
                path: '/healthz'
                port: 8080
              }
              periodSeconds: 3
              timeoutSeconds: 3
              failureThreshold: 40
            }
          ]
        }
      ]
      scale: {
        minReplicas: 0
        maxReplicas: 1
      }
    }
  }
  dependsOn: [
    data
  ]
}

output keyVault string = kv.name
output registry string = acr.name
output provisionJob string = names.provision
output ingestJob string = names.ingest
output mcpTokenSecret string = secretNames.mcpToken
output mcpUrl string = 'https://${mcpHost}/mcp'
