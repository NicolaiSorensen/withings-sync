// Stage "data" of main.bicep: the two DSN secrets, who may read which secret, and the manual
// provision job that creates the `withings` database and its two roles on garmin's existing
// PostgreSQL server. Nothing on that server is declared here (TLS, firewall, version stay
// garmin's): it is only referenced.

param location string
param tags object
@description('Resource names from main.bicep.')
param names object
@description('{ingest, mcp, provision}, each {id, principalId}.')
param identities object
@description('Secret names in the shared Key Vault, from main.bicep.')
param secretNames object

param postgresFqdn string
param postgresAdminLogin string
@secure()
param ingestPassword string
@secure()
param mcpPassword string
param writeDsns bool
param seedSession bool
param clientCredentials bool

param environmentId string
param registryServer string
param opsImage string

var secretsUserRoleId = '4633458b-17de-408a-b874-0445c86b69e6'
var vaultUri = 'https://${names.keyVault}${environment().suffixes.keyvaultDns}/'

resource kv 'Microsoft.KeyVault/vaults@2024-11-01' existing = {
  name: names.keyVault
}

// verify-full: sqlx checks the certificate chain and host name against its bundled web roots.
var dsnTail = '@${postgresFqdn}:5432/withings?sslmode=verify-full'

resource dsnIngest 'Microsoft.KeyVault/vaults/secrets@2024-11-01' = if (writeDsns) {
  parent: kv
  name: secretNames.dsn
  properties: {
    value: 'postgresql://withings_ingest:${uriComponent(ingestPassword)}${dsnTail}'
    contentType: 'text/plain'
  }
}

resource dsnMcp 'Microsoft.KeyVault/vaults/secrets@2024-11-01' = if (writeDsns) {
  parent: kv
  name: secretNames.mcpDsn
  properties: {
    value: 'postgresql://withings_mcp:${uriComponent(mcpPassword)}${dsnTail}'
    contentType: 'text/plain'
  }
}

// ------------------------------------------------------------------ who may read which secret
// Each grant is on one secret, never on the vault: garmin's secrets stay unreadable to the
// withings identities, except the server admin password the provision job needs.
var grants = concat(
  [
    {
      secret: secretNames.dsn
      principalId: identities.ingest.principalId
    }
    {
      secret: secretNames.mcpDsn
      principalId: identities.mcp.principalId
    }
    {
      secret: secretNames.mcpToken
      principalId: identities.mcp.principalId
    }
    {
      secret: secretNames.pgAdmin
      principalId: identities.provision.principalId
    }
    {
      secret: secretNames.ingestPassword
      principalId: identities.provision.principalId
    }
    {
      secret: secretNames.mcpPassword
      principalId: identities.provision.principalId
    }
  ],
  clientCredentials
    ? [
        {
          secret: secretNames.clientId
          principalId: identities.ingest.principalId
        }
        {
          secret: secretNames.clientSecret
          principalId: identities.ingest.principalId
        }
      ]
    : [],
  seedSession
    ? [
        {
          secret: secretNames.seed
          principalId: identities.ingest.principalId
        }
      ]
    : []
)

resource grantedSecrets 'Microsoft.KeyVault/vaults/secrets@2024-11-01' existing = [
  for g in grants: {
    parent: kv
    name: g.secret
  }
]

resource secretReaders 'Microsoft.Authorization/roleAssignments@2022-04-01' = [
  for (g, i) in grants: {
    name: guid(kv.id, g.secret, g.principalId, secretsUserRoleId)
    scope: grantedSecrets[i]
    properties: {
      principalId: g.principalId
      principalType: 'ServicePrincipal'
      roleDefinitionId: subscriptionResourceId('Microsoft.Authorization/roleDefinitions', secretsUserRoleId)
    }
    dependsOn: [
      dsnIngest
      dsnMcp
    ]
  }
]

// ------------------------------------------------------------------ provision job (manual)
// psql as the server admin over provision.sql: the `withings` database, withings_ingest and
// withings_mcp with their passwords and grants. Idempotent; setup.ps1 runs it on every
// deploy. The schema itself is not applied here: withings-ingest applies db-migrations/pg.
resource provision 'Microsoft.App/jobs@2025-07-01' = {
  name: names.provision
  location: location
  tags: tags
  identity: {
    type: 'UserAssigned'
    userAssignedIdentities: {
      '${identities.provision.id}': {}
    }
  }
  properties: {
    environmentId: environmentId
    workloadProfileName: 'Consumption'
    configuration: {
      triggerType: 'Manual'
      replicaTimeout: 300
      replicaRetryLimit: 0
      manualTriggerConfig: {
        parallelism: 1
        replicaCompletionCount: 1
      }
      registries: [
        {
          server: registryServer
          identity: identities.provision.id
        }
      ]
      secrets: [
        {
          name: 'pg-admin-password'
          keyVaultUrl: '${vaultUri}secrets/${secretNames.pgAdmin}'
          identity: identities.provision.id
        }
        {
          name: 'db-ingest-password'
          keyVaultUrl: '${vaultUri}secrets/${secretNames.ingestPassword}'
          identity: identities.provision.id
        }
        {
          name: 'db-mcp-password'
          keyVaultUrl: '${vaultUri}secrets/${secretNames.mcpPassword}'
          identity: identities.provision.id
        }
      ]
    }
    template: {
      containers: [
        {
          name: 'psql'
          image: opsImage
          command: [
            'psql'
          ]
          args: [
            '--no-psqlrc'
            '--quiet'
            '--set=ON_ERROR_STOP=1'
            '--file=/opt/withings/provision.sql'
          ]
          env: [
            {
              name: 'PGHOST'
              value: postgresFqdn
            }
            {
              name: 'PGDATABASE'
              value: 'postgres'
            }
            {
              name: 'PGUSER'
              value: postgresAdminLogin
            }
            {
              name: 'PGSSLMODE'
              value: 'verify-full'
            }
            {
              name: 'PGSSLROOTCERT'
              value: 'system'
            }
            {
              name: 'PGPASSWORD'
              secretRef: 'pg-admin-password'
            }
            {
              name: 'INGEST_PW'
              secretRef: 'db-ingest-password'
            }
            {
              name: 'MCP_PW'
              secretRef: 'db-mcp-password'
            }
          ]
          resources: {
            cpu: json('0.25')
            memory: '0.5Gi'
          }
        }
      ]
    }
  }
  dependsOn: [
    secretReaders
  ]
}
